//! The Devices page: everything in the home, as devices or as the entities they provide, in
//! groups that fold, with a switch for the things that can be switched.

use std::collections::{BTreeMap, BTreeSet};

use irori_types::{
    BinarySensorCapabilities, BinarySensorClass, Capabilities, Device, DeviceId, Entity, EntityId,
    EntityState, ExtensionId, LightTurnOn, SensorCapabilities, SensorClass, SensorValue, State,
};
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;

use crate::api::Home;

pub(crate) mod builder;
mod controls;
pub(crate) use controls::moment::when;
mod glance;
mod grouping;
mod tables;
mod updates;

use self::builder::{HELPER_KINDS, HelperBuilder, HelperKind};
pub(crate) use self::controls::moment::when as controls_when;
pub(crate) use self::controls::{
    alarm_words, calendar_words, camera_picture, camera_words, climate_words, fan_words, fill,
    humidifier_words, lock_words, media_player_words, mower_words, number, opening_words,
    remote_words, schedule_words, timer_words, todo_words, unit_of, update_words, vacuum_words,
    water_heater_words, weather_words, wording,
};
pub(crate) use self::controls::{control, kept};

/// What a row needs to show a command on its way and what came back from it.
#[derive(Debug, Clone, Copy)]
pub struct Controls {
    /// Entities with a command in flight.
    pub busy: RwSignal<BTreeSet<EntityId>>,
    /// Why the last command on an entity was refused, until the next one succeeds.
    pub failures: RwSignal<BTreeMap<EntityId, String>>,
    /// Which way a switch was last asked to go, while its device hasn't said it's there yet.
    /// The knob travels at once and waits there; it springs back if the device never follows.
    pub asked: RwSignal<BTreeMap<EntityId, (bool, u64)>>,
    /// Ask an entity to turn on (`true`) or off (`false`).
    pub set_on: Callback<(EntityId, bool)>,
    /// Ask a light to come on with this brightness, color temperature or color.
    pub set_light: Callback<(EntityId, LightTurnOn)>,
    /// Ask an entity for one of its kind's actions, with that action's data: a button's
    /// `press`, a number's `set_value`, a cover's `set_position`.
    pub act: Callback<(EntityId, &'static str, Option<serde_json::Value>)>,
}

/// Whether a device matches the shared Devices/Entities search: name, id, area, make, model.
fn matches_device(home: &Home, device: &Device, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let haystack = [
        device.name.to_string(),
        device.id.to_string(),
        device.protocol.to_string(),
        device
            .description
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
        device.manufacturer.clone().unwrap_or_default(),
        device.model.clone().unwrap_or_default(),
        home.area_of(device).unwrap_or_default(),
    ];
    haystack
        .iter()
        .any(|field| field.to_lowercase().contains(needle))
}

/// Which view the page shows. Remembered per browser, because it's a preference about reading
/// rather than anything Irori needs to know.
const VIEW_KEY: &str = "irori.devices.view";

/// The ways to look at what's in the home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Showing {
    /// One row per device. The default: a device is the thing a person bought and put somewhere.
    Devices,
    /// Every entity with its reading and its switch.
    Entities,
    /// Values Irori keeps itself, rather than a device reporting them.
    Helpers,
    /// Every protocol's network, drawn as one around Irori (`network_map.rs`). The whole home's,
    /// so not offered to someone who has only some of its rooms.
    Network,
}

impl Showing {
    const ALL: [Showing; 4] = [
        Showing::Devices,
        Showing::Entities,
        Showing::Helpers,
        Showing::Network,
    ];

    fn key(self) -> &'static str {
        match self {
            Showing::Devices => "devices",
            Showing::Entities => "entities",
            Showing::Helpers => "helpers",
            Showing::Network => "network",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Showing::Devices => "Devices",
            Showing::Entities => "Entities",
            Showing::Helpers => "Helpers",
            Showing::Network => "Network map",
        }
    }
}

#[component]
pub fn Devices() -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let crate::Session(session) = expect_context::<crate::Session>();
    let owner = move || session.with(|session| session.as_ref().is_none_or(|s| s.owner));
    let limited = move || session.with(|s| s.as_ref().is_some_and(crate::api::Session::limited));
    let filter = RwSignal::new(String::new());
    let adding = RwSignal::new(false);
    let adding_helper = RwSignal::new(false);
    let showing = RwSignal::new(remembered_view());
    provide_context(HelperTrouble(RwSignal::new(None)));
    let waiting = crate::waiting::everything_waiting(live);
    // How many devices extensions have found that aren't in the home, key-waiting ones included.
    let found = Memo::new(move |_| {
        live.home.with(|home| {
            home.held
                .iter()
                .filter(|device| device.protocol != HELPERS)
                .count()
        }) + crate::waiting::count(&waiting.get())
    });

    Effect::new(move |_| remember(VIEW_KEY, showing.get().key()));
    // Someone with only some rooms can't read the networks, which name devices in every room.
    Effect::new(move |_| {
        if limited() && showing.get() == Showing::Network {
            showing.set(Showing::Devices);
        }
    });

    view! {
        <div class="page-head">
            <h1>"Devices"</h1>
            {move || crate::segmented::segmented(
                "What to show",
                Showing::ALL
                    .into_iter()
                    .filter(|view| *view != Showing::Network || !limited())
                    .map(|view| (view, view.label()))
                    .collect(),
                showing.into(),
                move |view| showing.set(view),
            )}
            // Helpers aren't devices and don't arrive through an extension — making one is a
            // name and nothing else — so the Helpers tab gets its own button, not a card in the
            // add-a-device flow pretending a helper is something an extension found.
            {move || if !owner() {
                // Bringing devices in and making helpers is setup: the owner's.
                ().into_any()
            } else if showing.get() == Showing::Helpers {
                view! {
                    <button
                        type="button"
                        class="adder"
                        on:click=move |_| adding_helper.set(true)
                    >
                        <span class="plus" aria-hidden="true">"+"</span>
                        "Add helper"
                    </button>
                }
                    .into_any()
            } else {
                // What extensions have found is only ever listed under "+ Add device": nothing
                // joins the home on its own, so the page shows the home and the button says how
                // much is waiting to be looked at.
                view! {
                    <button type="button" class="adder" on:click=move |_| adding.set(true)>
                        <span class="plus" aria-hidden="true">"+"</span>
                        "Add device"
                        {move || {
                            let found = found.get();
                            (found > 0).then(|| view! {
                                <span
                                    class="count-badge"
                                    aria-label=format!("{found} found")
                                >
                                    {found}
                                </span>
                            })
                        }}
                    </button>
                }
                    .into_any()
            }}
        </div>

        // Something found and waiting is worth saying even with the panel closed: it's the one
        // thing on this page only a person can fix.
        {move || {
            let waiting = crate::waiting::count(&waiting.get());
            (waiting > 0 && !adding.get()).then(|| view! {
                <p class="nudge">
                    {format!(
                        "{waiting} device{} found that Irori cannot use yet. ",
                        if waiting == 1 { "" } else { "s" },
                    )}
                    <button type="button" class="quiet-button" on:click=move |_| adding.set(true)>
                        "See what they need"
                    </button>
                </p>
            })
        }}
        {move || adding.get().then(|| view! {
            <crate::modal::Modal title="Add a device".to_owned() on_close=move || adding.set(false)>
                <AddDevice />
            </crate::modal::Modal>
        })}

        {move || matches!(showing.get(), Showing::Devices | Showing::Entities)
            .then(|| view! { <updates::Updates /> })}

        {move || (showing.get() != Showing::Network).then(|| view! {
            <input
                class="filter"
                type="search"
                placeholder=if showing.get() == Showing::Helpers {
                    "Search by name, ID or kind"
                } else {
                    "Search by name, ID, room or make"
                }
                aria-label="Search"
                prop:value=filter
                on:input:target=move |ev| filter.set(ev.target().value())
            />
        })}

        // The two lists watch the home themselves, and only what they're made of (`tables.rs`).
        // Helpers are redrawn when a helper changes and not with every reading in the home, so
        // a text being typed into one isn't taken away by a sensor across the house.
        {move || match showing.get() {
            Showing::Devices => view! {
                <tables::DeviceTable filter=filter />
                // Kept for a person to deal with, like what's found: the owner's.
                {move || owner().then(|| view! { <crate::gone::GoneDevices /> })}
            }
            .into_any(),
            Showing::Entities => view! { <tables::EntityTable filter=filter /> }.into_any(),
            Showing::Helpers => view! {
                {move || expect_context::<HelperTrouble>().0.get().map(|why| view! {
                    <p class="banner">{why}</p>
                })}
                <tables::HelperTable filter=filter />
            }
            .into_any(),
            // Only for someone with the whole home; the effect above moves anyone else off it.
            Showing::Network => (!limited())
                .then(|| view! { <crate::network_map::NetworkMap /> })
                .into_any(),
        }}
        {move || adding_helper.get().then(|| view! {
            <crate::modal::Modal
                title="Add a helper".to_owned()
                on_close=move || adding_helper.set(false)
                wide=true
            >
                <HelperBuilder on_added=move || adding_helper.set(false) />
            </crate::modal::Modal>
        })}
    }
}

/// A protocol's icon, or its initial when it has none. Always an `<img>`: an extension's SVG
/// is loaded as an image, where it can't run script (`docs/specs/extensions.md`).
pub fn icon(protocol: &str, has_icon: bool) -> AnyView {
    if has_icon {
        view! {
            <img
                class="protocol-icon"
                src=format!("/api/extensions/{protocol}/icon.svg")
                alt=""
                width="20"
                height="20"
            />
        }
        .into_any()
    } else {
        let initial = protocol
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase().to_string())
            .unwrap_or_default();
        view! { <span class="protocol-icon letter" aria-hidden="true">{initial}</span> }.into_any()
    }
}

/// The protocol that keeps helpers.
const HELPERS: &str = "helpers";

/// Which kind of helper an entity is the helper itself of — its place in the kinds, table, word
/// and icon — and nothing for the entities a helper has beside itself (a button's event).
pub(crate) fn helper_kind_of(
    entity: &Entity,
) -> Option<(usize, &'static str, &'static str, &'static str)> {
    let (prefix, _) = entity.unique_id.as_str().split_once('-')?;
    HELPER_KINDS
        .iter()
        .enumerate()
        .find(|(_, kind)| kind.prefix == prefix)
        .map(|(at, kind)| {
            (
                at,
                kind.table,
                kind.word,
                irori_ui_kit::entity_icon::helper(kind.table),
            )
        })
}

/// What a helper's row has beside an entity's: its name, changed where it stands; what it is
/// and what flows start from; why it has no value, when it can't be worked out; and a way to
/// remove it.
pub(crate) struct HelperBits {
    pub name: AnyView,
    pub under: AnyView,
    pub tools: AnyView,
}

pub(crate) fn helper_bits(entity: &Entity) -> Option<HelperBits> {
    let (prefix, id) = entity.unique_id.as_str().split_once('-')?;
    let kind: HelperKind = *HELPER_KINDS.iter().find(|kind| kind.prefix == prefix)?;
    let id = id.to_owned();
    let live = expect_context::<crate::Live>();
    let trouble = expect_context::<HelperTrouble>().0;
    let entity_id = entity.id.clone();
    let name = entity.name.to_string();

    // Renamed where it stands: it has one name, kept with its definition (ROADMAP D36).
    let renaming = RwSignal::new(false);
    let draft = RwSignal::new(String::new());
    let save = {
        let (entity_id, before) = (entity_id.clone(), name.clone());
        move || {
            let typed = draft.get_untracked();
            renaming.set(false);
            if typed.trim() == before {
                return;
            }
            let Some(named) = crate::settings::named(typed, trouble) else {
                return;
            };
            let entity_id = entity_id.clone();
            spawn_local(async move {
                match crate::api::rename_entity(&entity_id, Some(named)).await {
                    Ok(()) => {
                        trouble.set(None);
                        crate::refresh(live);
                    }
                    Err(why) => trouble.set(Some(why)),
                }
            });
        }
    };
    let names = {
        let (shown, from) = (name.clone(), name.clone());
        crate::inline::editable(
            format!("Rename {name}"),
            "What to call it",
            renaming.into(),
            draft,
            move || view! { <span class="name">{shown.clone()}</span> }.into_any(),
            move || {
                draft.set(from.clone());
                renaming.set(true);
            },
            save,
            move || renaming.set(false),
        )
    };

    // What a flow starts from, for a button or a timer: its event.
    let fires = live.home.with_untracked(|home| {
        let fired = [format!("pressed-{id}"), format!("timerevent-{id}")];
        home.entities
            .iter()
            .filter(|other| other.protocol.as_str() == HELPERS)
            .find(|other| {
                fired
                    .iter()
                    .any(|unique| other.unique_id.as_str() == unique)
            })
            .map(|other| other.id.to_string())
    });
    let problem = {
        let entity_id = entity_id.clone();
        Memo::new(move |_| {
            live.home.with(|home| {
                home.states
                    .iter()
                    .find(|state| state.entity_id == entity_id && state.state.is_none())
                    .and_then(|state| {
                        state
                            .attributes
                            .iter()
                            .find(|(key, _)| key.as_str() == "problem")
                            .and_then(|(_, why)| why.as_str().map(str::to_owned))
                    })
            })
        })
    };
    let under = view! {
        <span class="helper-under">
            {fires.map(|fires| view! {
                <span class="muted small">"starts flows as " <code>{fires}</code></span>
            })}
        </span>
        {move || problem.get().map(|why| view! { <span class="helper-problem">{why}</span> })}
    }
    .into_any();

    // Removed after a second press, in the row: what goes is said where it is.
    let asking = RwSignal::new(false);
    let remove = move |event: web_sys::MouseEvent| {
        if !crate::modal::on_its_own(&event) {
            return;
        }
        let id = id.clone();
        spawn_local(async move {
            match crate::api::remove_helper(kind.table, &id).await {
                Ok(()) => {
                    trouble.set(None);
                    crate::refresh(live);
                }
                Err(why) => trouble.set(Some(why)),
            }
        });
    };
    let tools = view! {
        <span class="helper-tools" class:asking=move || asking.get()>
            <button
                type="button"
                class="icon-button trash"
                aria-label=format!("Remove {name}")
                title="Remove"
                aria-expanded=move || asking.get().to_string()
                on:click=move |_| asking.update(|asking| *asking = !*asking)
            >
                <svg class="icon" viewBox="0 0 24 24" fill="none" stroke="currentColor"
                    stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <g class="trash-lid"><path d="M3.5 6h17" /><path d="M9 6V4.5a1.5 1.5 0 0 1 1.5-1.5h3A1.5 1.5 0 0 1 15 4.5V6" /></g>
                    <path d="M18.5 6.5 17.6 19.6a2 2 0 0 1-2 1.9H8.4a2 2 0 0 1-2-1.9L5.5 6.5" />
                    <path class="trash-lines" d="M10 10.5v6.5M14 10.5v6.5" />
                </svg>
            </button>
            <span class="remove-ask" inert=move || (!asking.get()).then_some("")>
                <span class="muted small">"Flows that read it will no longer find it."</span>
                <button type="button" class="quiet-button" on:click=move |_| asking.set(false)>
                    "Cancel"
                </button>
                <button type="button" class="danger-solid" on:click=remove>"Remove"</button>
            </span>
        </span>
    }
    .into_any();
    Some(HelperBits {
        name: names,
        under,
        tools,
    })
}

/// The Helpers tab with nothing on it: what a helper is, and how to make one.
pub(crate) fn no_helpers() -> AnyView {
    view! {
        <section class="card">
            <h2>"No helpers yet"</h2>
            <p class="muted">
                "A helper is a value stored by Irori instead of reported by a device: a switch "
                "for \"guests are over\", a number for evening brightness, a button for \"movie "
                "time\". It keeps its value across restarts. Flows can read it, set it and start "
                "from it. Create one with \"+ Add helper\" above."
            </p>
        </section>
    }
    .into_any()
}

/// Why the last change to a helper was refused, shared by the form and the rows.
#[derive(Debug, Clone, Copy)]
struct HelperTrouble(RwSignal<Option<String>>);

/// A device's battery, if one of its entities reports one: a percentage from a battery sensor,
/// or low/ok from a battery binary sensor. `None` when it doesn't have one, which is most
/// mains-powered things.
pub(crate) fn battery_of(home: &Home, device: &DeviceId) -> Option<String> {
    home.entities
        .iter()
        .filter(|entity| entity.device_id.as_ref() == Some(device))
        .filter(|entity| {
            matches!(
                entity.capabilities,
                Capabilities::Sensor(SensorCapabilities {
                    device_class: Some(SensorClass::Battery),
                    ..
                }) | Capabilities::BinarySensor(BinarySensorCapabilities {
                    device_class: Some(BinarySensorClass::Battery),
                })
            )
        })
        .find_map(|entity| {
            let state = home
                .states
                .iter()
                .find(|state| state.entity_id == entity.id)?;
            battery_reading(entity, state)
        })
}

pub(crate) fn battery_reading(entity: &Entity, state: &EntityState) -> Option<String> {
    match (&entity.capabilities, state.state.as_ref()) {
        (
            Capabilities::Sensor(SensorCapabilities {
                device_class: Some(SensorClass::Battery),
                unit,
                ..
            }),
            Some(State::Sensor(sensor)),
        ) => Some(match &sensor.value {
            SensorValue::Number(n) => {
                format!("{}{}", number(*n), unit.as_deref().unwrap_or("%"))
            }
            SensorValue::Text(text) => text.clone(),
        }),
        (
            Capabilities::BinarySensor(BinarySensorCapabilities {
                device_class: Some(BinarySensorClass::Battery),
            }),
            Some(State::BinarySensor(sensor)),
        ) => Some(if sensor.on { "Low" } else { "OK" }.to_owned()),
        _ => None,
    }
}

/// The view this browser was last shown. Browser storage can be unavailable or refused, and it
/// only holds a preference, so anything unexpected just means the default.
fn remembered_view() -> Showing {
    let saved = stored(VIEW_KEY);
    Showing::ALL
        .into_iter()
        .find(|view| saved.as_deref() == Some(view.key()))
        .unwrap_or(Showing::Devices)
}

pub fn stored(key: &str) -> Option<String> {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item(key).ok().flatten())
}

pub fn remember(key: &str, value: &str) {
    if let Ok(Some(storage)) = window().local_storage() {
        let _ = storage.set_item(key, value);
    }
}

/// Where devices come from: pick the extension a device speaks, see everything it has found,
/// and add the ones that belong in the home.
///
/// There's no "scan now" button because there's nothing to scan on demand: protocols that find
/// devices are always listening. Nothing an extension finds joins the home on its own — this is
/// the only way in (`docs/specs/config.md` §3.2).
#[component]
fn AddDevice() -> impl IntoView {
    let live = expect_context::<crate::Live>();
    // Which extension's screen is open, if any — at most one at a time.
    let selected = RwSignal::new(None::<ExtensionId>);
    // The one just left, so going back lands on its card — the card the screen grew out of.
    let came_from = StoredValue::new(None::<ExtensionId>);
    // The extensions and how much each has — not the readings. A redraw on every sensor report
    // would throw away a key being pasted into a form below (D33).
    let extensions = Memo::new(move |_| {
        let home = live.home.get();
        home.extensions
            .iter()
            // Helpers are an extension for the core's own reasons (D40), but nothing here finds
            // a helper: you make one, by naming it. That has its own button on the Helpers tab.
            .filter(|(id, _)| id.as_str() != HELPERS)
            // Only extensions that bring devices: an automation engine or a page has none to
            // find, so offering it here would be a door to nowhere.
            .filter(|(_, extension)| !extension.entity_kinds.is_empty())
            .map(|(id, extension)| {
                let here = home
                    .devices
                    .iter()
                    .filter(|device| device.protocol.as_str() == id.as_str())
                    .count();
                let found = home
                    .held
                    .iter()
                    .filter(|device| device.protocol == id.as_str())
                    .count()
                    + extension
                        .waiting
                        .iter()
                        .filter(|item| item.step.is_none())
                        .count();
                (id.clone(), extension.clone(), here, found)
            })
            .collect::<Vec<_>>()
    });
    let ids = Memo::new(move |_| {
        extensions.with(|all| all.iter().map(|(id, ..)| id.clone()).collect::<Vec<_>>())
    });
    // Going somewhere inside the window is a change of its own (`transition.rs`): the step being
    // left slides away and the card you picked grows into the next step's heading, or shrinks
    // back into its card.
    let go = move |to: Option<ExtensionId>| {
        let kind = crate::transition::step(to.is_some());
        if to.is_none() {
            came_from.set_value(selected.get_untracked());
        }
        crate::transition::around(kind, move || selected.set(to));
    };

    view! {
        {move || match selected.get() {
            // Step one: which extension does this device speak? Cards rather than a list that
            // expands in place — the second step is a screen of its own, and a row that grows
            // while the rows below it stay put reads as a disclosure, not as going somewhere.
            None => view! {
                <section class="add-device add-step">
                    <div class="add-intro">
                        <p class="muted">
                            "Irori connects to devices through extensions. Select the extension "
                            "for your device's protocol to see the devices it found."
                        </p>
                        <A href="/extensions" attr:class="quiet-button">"Manage extensions"</A>
                    </div>
                    // Keyed by extension, so a card arrives once and then keeps up — what it
                    // has found and what's in the home change while the window is open.
                    <div class="protocol-cards">
                        <For
                            each=move || ids.get()
                            key=|id| id.clone()
                            children=move |id| {
                                let i = ids
                                    .with_untracked(|ids| ids.iter().position(|known| *known == id))
                                    .unwrap_or(0);
                                let back_here = came_from.get_value().as_ref() == Some(&id);
                                protocol_card(i, id, extensions, back_here, go)
                            }
                        />
                    </div>
                </section>
            }
                .into_any(),
            // Step two: that one extension, and nothing else — what it can be asked to do, what
            // it has found, and what of it is already in the home.
            Some(id) => view! { <ProtocolStep id=id on_back=move || go(None) /> }.into_any(),
        }}
    }
}

/// One extension, as something to press: its icon, its name, and what it has.
fn protocol_card(
    i: usize,
    id: ExtensionId,
    extensions: Memo<Vec<(ExtensionId, crate::api::Extension, usize, usize)>>,
    back_here: bool,
    go: impl Fn(Option<ExtensionId>) + Copy + 'static,
) -> impl IntoView {
    let pick = {
        let id = id.clone();
        move |event: ev::MouseEvent| {
            // The card grows into the next step's heading: it takes the heading's name for the
            // change, and gives it up again once it's gone.
            crate::transition::name_target(&event, "add-hero");
            go(Some(id.clone()))
        }
    };
    let style = format!(
        "--i: {i}{}",
        if back_here {
            "; view-transition-name: add-hero"
        } else {
            ""
        }
    );
    let this = {
        let id = id.clone();
        move || {
            extensions.with(|all| {
                all.iter()
                    .find(|(known, ..)| *known == id)
                    .map(|(_, extension, here, found)| (extension.clone(), *here, *found))
            })
        }
    };
    let Some((extension, _, _)) = this() else {
        return ().into_any();
    };
    let counts = this.clone();
    let state = this.clone();

    view! {
        <button type="button" class="protocol-card" style=style on:click=pick>
            {icon(id.as_str(), extension.has_icon)}
            <span class="name">{extension.name.clone()}</span>
            <span class="badge">{how(&extension.iot_class)}</span>
            {move || state().map(|(extension, ..)| view! {
                <span
                    class="state"
                    class:ok=extension.state == "running"
                    class:wants-setup=extension.state == "needs_setup"
                >
                    {extension.state.replace('_', " ")}
                </span>
            })}
            <span class="protocol-card-counts">
                {move || counts().map(|(_, here, found)| view! {
                    {(found > 0).then(|| view! {
                        <span class="found-count">{format!("{found} found")}</span>
                    })}
                    <span class="muted small">{format!("{here} in your home")}</span>
                })}
            </span>
        </button>
    }
    .into_any()
}

/// How long a device that was just added stays drawn in the found list while it leaves it. A
/// little longer than the leaving itself (`--dur-layout`, after the check has shown for
/// `--dur-base`), so it's never cut short.
const LEAVING_FOR: std::time::Duration = std::time::Duration::from_millis(700);

/// What one extension has found, and what of it is already in the home: the screen you open to
/// add a device is also where you watch it arrive and move across.
#[component]
fn ProtocolStep(id: ExtensionId, #[prop(into)] on_back: Callback<()>) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let trouble = RwSignal::new(None::<String>);
    // The extension itself, for the heading: only the parts the heading shows, so a reading
    // arriving doesn't redraw it.
    //
    // Without how long its open actions have left: that number is different at every reading,
    // and everything drawn from this would be redrawn with it. `closing` keeps those instead.
    let extension = {
        let id = id.clone();
        Memo::new(move |_| {
            live.home.with(|home| {
                home.extensions
                    .iter()
                    .find(|(known, _)| **known == id)
                    .map(|(_, extension)| {
                        let mut extension = extension.clone();
                        extension.open_actions.clear();
                        extension
                    })
            })
        })
    };
    let closing = closing_times(live, id.clone());
    let forms = ActionForms::new();
    // Whether it opens its network for a while to find devices (Zigbee's permit join), rather
    // than hearing them announce themselves all the time. Only the first kind has a moment
    // when it's listening and a moment when it isn't.
    let opens = move || {
        extension.with(|e| {
            e.as_ref()
                .is_some_and(|e| e.actions.iter().any(|action| action.seconds.is_some()))
        })
    };
    let open_now = move || closing.with(|closing| !closing.is_empty());
    let missing = move || extension.with(|e| e.as_ref().is_some_and(|e| e.missing_hint.is_some()));
    let unpairs = move || extension.with(|e| e.as_ref().is_some_and(|e| e.unpairs));
    // The found device being unpaired, while its window is up.
    let unpairing = RwSignal::new(None::<crate::api::HeldDevice>);
    let name = move || extension.with(|e| e.as_ref().map(|e| e.name.clone()).unwrap_or_default());
    // A cloud protocol finds devices in an account, not on the network (tenet 10: say so). One
    // whose account isn't set up (secret settings, none saved) can only be finding devices
    // nearby, as SwitchBot does over Bluetooth: known once the catalog answers, and asked again
    // whenever the extension restarts, which is what saving its settings does.
    let account = RwSignal::new(true);
    // An action the protocol wants run when this page opens (ECHONET Lite's search): once, as
    // soon as the protocol says it's usable.
    {
        let id = id.clone();
        let fired = StoredValue::new(false);
        Effect::new(move |_| {
            if fired.get_value() {
                return;
            }
            let Some(action_id) = extension.with(|e| {
                e.as_ref().and_then(|e| {
                    e.actions
                        .iter()
                        .find(|a| a.on_open && e.available_actions.contains(&a.id))
                        .map(|a| a.id.clone())
                })
            }) else {
                return;
            };
            fired.set_value(true);
            let id = id.clone();
            spawn_local(async move {
                // Nothing to show if it fails: the button is still there to press.
                let _ = crate::api::trigger_action(&id, &action_id).await;
            });
        });
    }
    let cloud_class =
        move || extension.with(|e| e.as_ref().is_some_and(|e| is_cloud(&e.iot_class)));
    let restarts = Memo::new(move |_| {
        extension.with(|e| {
            e.as_ref()
                .filter(|e| is_cloud(&e.iot_class))
                .map(|e| e.state.clone())
        })
    });
    {
        let wanted = id.to_string();
        Effect::new(move |_| {
            if restarts.get().is_none() {
                return;
            }
            let wanted = wanted.clone();
            spawn_local(async move {
                if let Ok(catalog) = crate::api::fetch_catalog().await
                    && let Some(entry) = catalog.into_iter().find(|entry| entry.id == wanted)
                {
                    let secrets = entry
                        .config_schema
                        .as_ref()
                        .is_some_and(crate::settings_form::has_secrets);
                    account.set(!secrets || !entry.secrets_set.is_empty());
                }
            });
        });
    }
    let cloud = move || cloud_class() && account.get();
    let nearby = move || cloud_class() && !account.get();
    let unfinished =
        Memo::new(move |_| extension.with(|e| e.as_ref().and_then(crate::setup::unfinished)));
    let icon_there = move || extension.with(|e| e.as_ref().is_some_and(|e| e.has_icon));

    // What it has found that isn't in the home — what a device is, never what it's reporting, so
    // this changes when a device turns up or leaves, not every couple of seconds.
    let found = {
        let id = id.clone();
        Memo::new(move |_| {
            live.home.with(|home| {
                home.held
                    .iter()
                    .filter(|device| device.protocol == id.as_str())
                    .cloned()
                    .collect::<Vec<_>>()
            })
        })
    };
    // Devices just added, still drawn while they leave the found list.
    let leaving = RwSignal::new(Vec::<crate::api::HeldDevice>::new());
    // Devices with an add on its way.
    let busy = RwSignal::new(BTreeSet::<DeviceId>::new());
    // What the checkboxes have picked.
    let picked = RwSignal::new(BTreeSet::<DeviceId>::new());
    // The found list as drawn: what's found, and what's on its way out of it, in name order so a
    // device leaving keeps its place.
    let drawn = Memo::new(move |_| {
        let mut all = found.get();
        for device in leaving.get() {
            if !all.iter().any(|held| held.id == device.id) {
                all.push(device);
            }
        }
        all.sort_by(|a, b| {
            (a.name.as_str().to_lowercase(), a.id.as_str())
                .cmp(&(b.name.as_str().to_lowercase(), b.id.as_str()))
        });
        all
    });
    // The ones that can still be added: found, and not already on their way.
    let addable = Memo::new(move |_| {
        found
            .get()
            .into_iter()
            .map(|device| device.id)
            .filter(|id| !busy.with(|busy| busy.contains(id)))
            .collect::<Vec<_>>()
    });
    let chosen = Memo::new(move |_| {
        addable
            .get()
            .into_iter()
            .filter(|id| picked.with(|picked| picked.contains(id)))
            .collect::<Vec<_>>()
    });

    // What's already in the home: names and rooms, which change when a person changes them.
    let here = {
        let id = id.clone();
        Memo::new(move |_| {
            live.home.with(|home| {
                let mut here = home
                    .devices
                    .iter()
                    .filter(|device| device.protocol.as_str() == id.as_str())
                    .map(|device| {
                        let room = device
                            .area_id
                            .as_ref()
                            .and_then(|area| home.area(area))
                            .map(|area| area.name.to_string());
                        (device.id.clone(), device.name.to_string(), room)
                    })
                    .collect::<Vec<_>>();
                here.sort_by_key(|a| a.1.to_lowercase());
                here
            })
        })
    };

    // The first rows come in one after another as the step opens; one that turns up later
    // arrives on its own, with a glow that says it's new. After the step's first moment, a row
    // being drawn means a device just arrived.
    let opening = StoredValue::new(true);
    set_timeout(
        move || opening.set_value(false),
        std::time::Duration::from_millis(400),
    );

    // Adds each of `ids`, one after another. One that fails doesn't stop the rest, and the
    // trouble names it. Each one leaves the found list as its add comes back.
    let add = move |ids: Vec<DeviceId>| {
        if ids.is_empty() {
            return;
        }
        busy.update(|busy| busy.extend(ids.iter().cloned()));
        picked.update(|picked| picked.retain(|id| !ids.contains(id)));
        trouble.set(None);
        spawn_local(async move {
            let mut failed = Vec::new();
            for id in ids {
                let edit = crate::api::DeviceEdit {
                    added: Some(true),
                    ..Default::default()
                };
                let snapshot = found
                    .with_untracked(|found| found.iter().find(|device| device.id == id).cloned());
                match crate::api::edit_device(&id, &edit).await {
                    Ok(()) => {
                        if let Some(device) = snapshot {
                            leaving.update(|leaving| leaving.push(device));
                            let gone = id.clone();
                            set_timeout(
                                move || leaving.update(|leaving| leaving.retain(|d| d.id != gone)),
                                LEAVING_FOR,
                            );
                        }
                        crate::refresh(live);
                    }
                    Err(why) => {
                        let called = snapshot
                            .map(|device| device.name.to_string())
                            .unwrap_or_else(|| id.to_string());
                        failed.push(format!("{called}: {why}"));
                    }
                }
                busy.update(|busy| {
                    busy.remove(&id);
                });
            }
            if !failed.is_empty() {
                trouble.set(Some(format!("Could not add {}", failed.join("; "))));
            }
        });
    };

    // "Add all" and "Add selected": several found devices in one request, so a bridge that brings
    // a couple of hundred doesn't take a couple of hundred. They leave the found list together.
    // `all` sends no list, so the extension's every found device joins, as the button says.
    let whole = StoredValue::new(id.clone());
    let add_together = move |ids: Vec<DeviceId>, all: bool| {
        if ids.len() < 2 {
            add(ids);
            return;
        }
        busy.update(|busy| busy.extend(ids.iter().cloned()));
        picked.update(|picked| picked.retain(|id| !ids.contains(id)));
        trouble.set(None);
        let extension = whole.get_value();
        spawn_local(async move {
            let snapshot: Vec<_> = found.with_untracked(|found| {
                found
                    .iter()
                    .filter(|device| all || ids.contains(&device.id))
                    .cloned()
                    .collect()
            });
            let chosen = (!all).then_some(ids.as_slice());
            match crate::api::add_found_devices(&extension, chosen).await {
                Ok(_) => {
                    let gone: Vec<DeviceId> = snapshot.iter().map(|d| d.id.clone()).collect();
                    leaving.update(|leaving| leaving.extend(snapshot));
                    set_timeout(
                        move || leaving.update(|leaving| leaving.retain(|d| !gone.contains(&d.id))),
                        LEAVING_FOR,
                    );
                    crate::refresh(live);
                }
                Err(why) => trouble.set(Some(format!("Could not add the devices: {why}"))),
            }
            busy.update(|busy| busy.retain(|id| !ids.contains(id)));
        });
    };
    let add_all = move || add_together(addable.get_untracked(), true);
    let rooms_first = {
        let id = id.clone();
        Memo::new(move |_| {
            live.home
                .with(|home| crate::layout_offer::offered(home, &id))
        })
    };

    let back = move |_| on_back.run(());
    let protocol = id.clone();
    let for_actions = id.clone();
    let for_home = id.to_string();

    view! {
        <section class="add-device add-step">
            <button type="button" class="quiet-button protocol-back" on:click=back>
                <svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor"
                     stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                    <path d="M15 6l-6 6 6 6" />
                </svg>
                "All extensions"
            </button>
            <div class="add-step-head">
                {move || icon(protocol.as_str(), icon_there())}
                <h3>{name}</h3>
                {move || extension.with(|e| e.as_ref().map(|e| view! {
                    <span class="state" class:ok=e.state == "running">
                        {e.state.replace('_', " ")}
                    </span>
                }))}
            </div>
            {move || extension.get().map(|extension| view! {
                <ProtocolActions
                    id=for_actions.clone()
                    extension=extension
                    closing=closing
                    forms=forms.clone()
                />
            })}
            {move || unpairing.get().map(|device| view! {
                <crate::removal::RemoveDevice
                    id=device.id.clone()
                    name=device.name.to_string()
                    network=name()
                    unpairs=true
                    found=true
                    on_close=move || unpairing.set(None)
                    on_done=move || unpairing.set(None)
                />
            })}
            {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}

            // Setting it up is in its settings, as one flow: here is only the way there.
            {
                let id = id.clone();
                move || unfinished.get().map(|step| view! {
                    <div class="missing-hint setup-hint">
                        <p>{format!("Setup is not finished. Next step: {step}.")}</p>
                        <A href=format!("/extensions?settings={id}") attr:class="press">
                            "Continue setup"
                        </A>
                    </div>
                })
            }

            <div class="found">
                <crate::layout_offer::LayoutOffer
                    extension=id.clone()
                    first=Signal::derive(move || !addable.with(Vec::is_empty))
                />
                <div class="found-head">
                    <h4>
                        {move || if cloud() {
                            format!("Found in your {} account", name())
                        } else if nearby() {
                            "Found nearby".to_owned()
                        } else {
                            "Found on your network".to_owned()
                        }}
                        {move || {
                            let count = found.with(Vec::len);
                            (count > 0).then(|| view! { <span class="found-count">{count}</span> })
                        }}
                    </h4>
                    {move || {
                        let count = addable.with(Vec::len);
                        (count > 1).then(|| view! {
                            <label class="pick-all">
                                <input
                                    type="checkbox"
                                    prop:checked=move || {
                                        !addable.with(Vec::is_empty)
                                            && chosen.with(Vec::len) == addable.with(Vec::len)
                                    }
                                    on:change=move |ev| {
                                        if event_target_checked(&ev) {
                                            picked.update(|set| set.extend(addable.get_untracked()));
                                        } else {
                                            picked.update(BTreeSet::clear);
                                        }
                                    }
                                />
                                "Select all"
                            </label>
                        })
                    }}
                    <span class="found-actions">
                        {move || {
                            let chosen_now = chosen.get();
                            let all = addable.get();
                            if !chosen_now.is_empty() {
                                let count = chosen_now.len();
                                view! {
                                    <button
                                        type="button"
                                        class="primary"
                                        on:click=move |_| add_together(chosen.get_untracked(), false)
                                    >
                                        {format!("Add selected ({count})")}
                                    </button>
                                }
                                    .into_any()
                            } else if !all.is_empty() {
                                let count = all.len();
                                view! {
                                    // One main button at a time: the rooms come first.
                                    <button
                                        type="button"
                                        class=move || if rooms_first.get() {
                                            "quiet-button"
                                        } else {
                                            "primary"
                                        }
                                        on:click=move |_| add_all()
                                    >
                                        {format!("Add all ({count})")}
                                    </button>
                                }
                                    .into_any()
                            } else {
                                ().into_any()
                            }
                        }}
                    </span>
                </div>
                <crate::history_offer::HistoryOffer extension=id.clone() />
                <crate::waiting::WaitingFor extension=id.clone() />
                {
                    let id = id.clone();
                    move || {
                        let hint = extension.with(|e| e.as_ref().and_then(|e| e.missing_hint.clone()))?;
                        Some(view! {
                            <div class="missing-hint">
                                <p class="muted small">{hint}</p>
                                <A
                                    href=format!("/extensions?settings={id}")
                                    attr:class="quiet-button"
                                >
                                    "Open settings"
                                </A>
                            </div>
                        })
                    }
                }
                {move || {
                    let nothing = drawn.with(Vec::is_empty) && {
                        let waiting = extension.with(|e| e.as_ref().is_some_and(|e| !e.waiting.is_empty()));
                        !waiting && unfinished.with(Option::is_none)
                    };
                    // Listening is only said while it's true. A protocol that opens its network
                    // for a minute isn't listening the rest of the time, and saying so sent
                    // people to hold a device's pairing button at a closed network.
                    let listening = !opens() || open_now();
                    nothing.then(|| if listening {
                        view! {
                            <div class="listening-empty">
                                <span class="listening-ring" aria-hidden="true"></span>
                                <p>
                                    {if cloud() {
                                        format!("Looking in your {} account…", name())
                                    } else if nearby() {
                                        format!("Listening for {} devices nearby…", name())
                                    } else {
                                        format!("Listening for {} devices on your network…", name())
                                    }}
                                </p>
                                <p class="muted small">
                                    {if cloud() {
                                        "Devices in the account appear here when it responds. "
                                    } else if nearby() {
                                        "Devices found nearby appear here within a few seconds. "
                                    } else if missing() {
                                        // Its own note, below, says what to check.
                                        ""
                                    } else {
                                        "Devices appear here a few seconds after they join. "
                                    }}
                                    "Devices already in your home are listed below."
                                </p>
                            </div>
                        }
                            .into_any()
                    } else {
                        let action = extension.with(|e| {
                            e.as_ref()
                                .and_then(|e| e.actions.iter().find(|a| a.seconds.is_some()))
                                .map(|action| action.label.clone())
                                .unwrap_or_default()
                        });
                        view! {
                            <div class="listening-empty closed">
                                <p class="muted small">
                                    "Nothing found yet. Press "
                                    <strong>{action}</strong>
                                    " above, then put the device into pairing mode."
                                </p>
                            </div>
                        }
                            .into_any()
                    })
                }}
                <ul class="device-cards">
                    <For
                        each=move || drawn.get()
                        key=|device| device.id.clone()
                        children=move |device| {
                            let i = found.with_untracked(|found| {
                                found.iter().position(|d| d.id == device.id).unwrap_or(0)
                            });
                            let arrived = !opening.get_value();
                            let id = device.id.clone();
                            let is_leaving = {
                                let id = id.clone();
                                Memo::new(move |_| leaving.with(|l| l.iter().any(|d| d.id == id)))
                            };
                            let is_busy = {
                                let id = id.clone();
                                Memo::new(move |_| busy.with(|busy| busy.contains(&id)))
                            };
                            let is_picked = {
                                let id = id.clone();
                                Memo::new(move |_| picked.with(|picked| picked.contains(&id)))
                            };
                            let chips = provides(&device.provides);
                            let toggle = {
                                let id = id.clone();
                                move |ev| {
                                    let on = event_target_checked(&ev);
                                    picked.update(|set| {
                                        if on {
                                            set.insert(id.clone());
                                        } else {
                                            set.remove(&id);
                                        }
                                    });
                                }
                            };
                            let add_one = {
                                let id = id.clone();
                                move |_| add(vec![id.clone()])
                            };
                            let unpair_one = {
                                let device = device.clone();
                                move |_| unpairing.set(Some(device.clone()))
                            };
                            let made = [device.manufacturer.clone(), device.model.clone()]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join(" · ");
                            let name = device.name.to_string();
                            view! {
                                <li
                                    class="device-card found-card"
                                    class:arrived=arrived
                                    class:leaving=is_leaving
                                    class:picked=is_picked
                                    style=format!("--i: {i}")
                                >
                                    <div class="device-card-inner">
                                        <label class="pick">
                                            <input
                                                type="checkbox"
                                                aria-label=format!("Select {name}")
                                                prop:checked=is_picked
                                                prop:disabled=move || is_leaving.get() || is_busy.get()
                                                on:change=toggle
                                            />
                                        </label>
                                        {icon(&device.protocol, icon_there())}
                                        <span class="device-card-text">
                                            <span class="name">{name.clone()}</span>
                                            {(!made.is_empty()).then(|| view! {
                                                <span class="device-card-made">{made}</span>
                                            })}
                                            <span class="provides">{chips}</span>
                                        </span>
                                        {unpairs().then(|| view! {
                                            <button
                                                type="button"
                                                class="quiet-button unpair-one"
                                                disabled=move || is_busy.get() || is_leaving.get()
                                                aria-label=format!("Unpair {name}")
                                                title="Remove it from the network without adding it"
                                                on:click=unpair_one
                                            >
                                                "Unpair"
                                            </button>
                                        })}
                                        <button
                                            type="button"
                                            class="add-one"
                                            class:busy=is_busy
                                            class:done=is_leaving
                                            disabled=move || is_busy.get() || is_leaving.get()
                                            aria-label=format!("Add {name}")
                                            on:click=add_one
                                        >
                                            <span class="add-one-label">"Add"</span>
                                            <svg class="add-one-check" viewBox="0 0 24 24" aria-hidden="true"
                                                 fill="none" stroke="currentColor" stroke-width="2.2"
                                                 stroke-linecap="round" stroke-linejoin="round">
                                                <path d="M5 12.5l4.5 4.5L19 7.5" pathLength="1" />
                                            </svg>
                                        </button>
                                    </div>
                                </li>
                            }
                        }
                    />
                </ul>
            </div>

            <div class="in-home">
                <h4>
                    "In your home"
                    {move || {
                        let count = here.with(Vec::len);
                        (count > 0).then(|| view! { <span class="found-count quiet">{count}</span> })
                    }}
                </h4>
                {move || here.with(Vec::is_empty).then(|| view! {
                    <p class="muted small">"No devices yet. Devices added above are listed here."</p>
                })}
                <ul class="device-cards">
                    <For
                        each=move || here.get()
                        key=|(id, name, room)| (id.clone(), name.clone(), room.clone())
                        children=move |(device, name, room)| {
                            let arrived = !opening.get_value();
                            let for_home = for_home.clone();
                            view! {
                                <li class="device-card home-card" class:arrived=arrived>
                                    <A
                                        href=format!("/devices/{device}")
                                        attr:class="device-card-inner"
                                    >
                                        {icon(&for_home, icon_there())}
                                        <span class="device-card-text">
                                            <span class="name">{name}</span>
                                            <span class="device-card-made">
                                                {room.unwrap_or_else(|| "No room".to_owned())}
                                            </span>
                                        </span>
                                        <svg class="home-chevron" viewBox="0 0 24 24" aria-hidden="true"
                                             fill="none" stroke="currentColor" stroke-width="2"
                                             stroke-linecap="round" stroke-linejoin="round">
                                            <path d="M9 6l6 6-6 6" />
                                        </svg>
                                    </A>
                                </li>
                            }
                        }
                    />
                </ul>
            </div>
        </section>
    }
}

/// What a found device would bring, as small labels: `2 sensors`, `1 light`.
fn provides(kinds: &BTreeMap<String, usize>) -> AnyView {
    if kinds.is_empty() {
        return view! { <span class="chip quiet">"nothing Irori can use yet"</span> }.into_any();
    }
    kinds
        .iter()
        .map(|(kind, count)| {
            let word = kind.replace('_', " ");
            let plural = match (*count, word.ends_with(['s', 'h', 'x'])) {
                (1, _) => "",
                (_, true) => "es",
                _ => "s",
            };
            view! { <span class="chip">{format!("{count} {word}{plural}")}</span> }
        })
        .collect_view()
        .into_any()
}

/// When each of an extension's open actions closes, on this browser's own clock (milliseconds,
/// as `Date.now()` counts them), by action id. Empty when none is open.
///
/// The server says how long is left, not when: a browser whose clock is off would count down
/// from the wrong place. Every reading says it again with a slightly smaller number, so a time
/// already held is only replaced when the new one differs by more than the readings' own jitter
/// — otherwise the countdown would twitch, and everything drawn from it would be redrawn every
/// couple of seconds.
fn closing_times(live: crate::Live, id: ExtensionId) -> RwSignal<BTreeMap<String, f64>> {
    /// How far a new reading may be from what's held before it's believed over it. Readings
    /// take a moment to arrive; a window that was really cut short or extended moves by more.
    const SLACK_MS: f64 = 1500.0;
    let closing = RwSignal::new(BTreeMap::<String, f64>::new());
    Effect::new(move |_| {
        let left = live.home.with(|home| {
            home.extensions
                .iter()
                .find(|(known, _)| **known == id)
                // A network map's own action (Zigbee's scan) stays open while it runs, but it
                // isn't the network listening for new devices.
                .map(|(_, extension)| {
                    let mut open = extension.open_actions.clone();
                    open.retain(|action, _| {
                        !extension.actions.iter().any(|known| {
                            &known.id == action && known.place == irori_types::ActionPlace::Network
                        })
                    });
                    open
                })
                .unwrap_or_default()
        });
        let now = web_sys::js_sys::Date::now();
        let held = closing.get_untracked();
        let mut next = BTreeMap::new();
        for (action, open) in left {
            let closes = now + open.closes_in_ms as f64;
            let closes = match held.get(&action) {
                Some(held) if (held - closes).abs() < SLACK_MS => *held,
                _ => closes,
            };
            next.insert(action, closes);
        }
        if next != held {
            closing.set(next);
        }
    });
    closing
}

/// The button for a protocol's declared action (Zigbee's permit-join, say) — nothing at all for
/// a protocol that declares none.
///
/// A protocol that declares one but doesn't say it's usable yet gets a sentence instead of the
/// button. Rendering nothing there is what made the feature look missing: the extension that has
/// the button is exactly the one that takes a while to come up, so whoever opens this first sees
/// an empty panel and concludes there's no such flow.
///
/// While a timed action is open the button is its countdown: a ring that drains, the time left,
/// and a press that closes it early. The button used to keep its words after a press, with a
/// paragraph underneath saying the network was open "briefly" — nobody could tell whether the
/// press had taken, or how long they had.
#[component]
fn ProtocolActions(
    id: ExtensionId,
    extension: crate::api::Extension,
    /// When each open action closes (`closing_times`).
    closing: RwSignal<BTreeMap<String, f64>>,
    /// What its forms hold, kept across redraws.
    forms: ActionForms,
    /// In the extension's settings, which show signing in and out; "+ Add device" shows only
    /// signing in.
    #[prop(optional)]
    account: bool,
) -> impl IntoView {
    let sending = RwSignal::new(None::<String>);
    let trouble = RwSignal::new(None::<String>);
    let live = expect_context::<crate::Live>();

    // The network map's buttons are on the map, not here; one run on opening has no button.
    let actions: Vec<_> = extension
        .actions
        .iter()
        .filter(|action| match action.place {
            irori_types::ActionPlace::AddDevice => !action.on_open,
            irori_types::ActionPlace::Network | irori_types::ActionPlace::Setup => false,
            irori_types::ActionPlace::Account => account || !action.ways.is_empty(),
        })
        .cloned()
        .collect();
    if actions.is_empty() {
        return ().into_any();
    }
    let (usable, waiting_on): (Vec<_>, Vec<_>) = actions.into_iter().partition(|action| {
        extension.available_actions.contains(&action.id) || forms.holding(&action.id)
    });
    // Signing in isn't offered to someone signed in, nor signing out to someone who isn't.
    let waiting_on: Vec<_> = waiting_on
        .into_iter()
        .filter(|action| action.place != irori_types::ActionPlace::Account)
        .collect();

    let not_yet = (!waiting_on.is_empty()).then(|| {
        let names = waiting_on
            .iter()
            .map(|action| action.label.clone())
            .collect::<Vec<_>>()
            .join(", ");
        let why = match extension.state.as_str() {
            "needs_setup" => "It needs a setting filled in first".to_owned(),
            // Still starting, or in no need of them: a sign-in while it is signed in.
            "running" => "Not available now".to_owned(),
            other => format!("It is {}", other.replace('_', " ")),
        };
        view! { <p class="muted small">{format!("{why}. \"{names}\" appears here when it is available.")}</p> }
    });

    // The time, for the countdown: read a few times a second, and only while this is drawn.
    let now = RwSignal::new(web_sys::js_sys::Date::now());
    let ticking = set_interval_with_handle(
        move || {
            if closing.with_untracked(|closing| !closing.is_empty()) {
                let at = web_sys::js_sys::Date::now();
                now.set(at);
                // One whose time is up is closed here without waiting to be told, and the
                // extension is read again to hear it from the source.
                if closing.with_untracked(|closing| closing.values().any(|closes| *closes <= at)) {
                    closing.update(|closing| closing.retain(|_, closes| *closes > at));
                    crate::refresh(live);
                }
            }
        },
        std::time::Duration::from_millis(250),
    )
    .ok();
    on_cleanup(move || {
        if let Some(ticking) = ticking {
            ticking.clear();
        }
    });

    // An action with ways is a small form of its own rather than a button.
    let (with_ways, usable): (Vec<_>, Vec<_>) = usable
        .into_iter()
        .partition(|action| !action.ways.is_empty());
    let fields = with_ways
        .into_iter()
        .map(|action| {
            let state = forms.of(&id, &action);
            let offered = extension.available_actions.contains(&action.id);
            view! { <ActionForm id=id.clone() action=action state=state offered=offered /> }
        })
        .collect_view();

    view! {
        <div class="protocol-actions">
            {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
            {fields}
            {usable
                .into_iter()
                .map(|action| {
                    let id = id.clone();
                    let forms = forms.clone();
                    let action_id = action.id.clone();
                    let seconds = action.seconds;
                    // One that opens for a while is confirmed by the extension, and waited for.
                    let timed = seconds.is_some();
                    let asked_of = extension.name.clone();
                    let is_busy = Memo::new({
                        let action_id = action_id.clone();
                        move |_| sending.get().as_deref() == Some(action_id.as_str())
                    });
                    // Milliseconds left, while it's open.
                    let left = {
                        let action_id = action_id.clone();
                        move || {
                            // Read again on every tick, but measured against the clock itself:
                            // the tick only runs while something is open, so the time it last
                            // wrote is from before this opened.
                            now.track();
                            let at = web_sys::js_sys::Date::now();
                            closing
                                .with(|closing| closing.get(&action_id).copied())
                                .map(|closes| (closes - at).max(0.0))
                        }
                    };
                    let is_open = Memo::new({
                        let action_id = action_id.clone();
                        move |_| closing.with(|closing| closing.contains_key(&action_id))
                    });
                    // What the ring is full at: the action's own length, or longer when
                    // something else opened it for longer (the bridge's own switch opens
                    // Zigbee's network for four minutes).
                    let whole = StoredValue::new(f64::from(seconds.unwrap_or(0)) * 1000.0);
                    let fraction = {
                        let left = left.clone();
                        move || {
                            let left = left().unwrap_or(0.0);
                            if left > whole.get_value() {
                                whole.set_value(left);
                            }
                            let whole = whole.get_value();
                            if whole > 0.0 { (left / whole).clamp(0.0, 1.0) } else { 0.0 }
                        }
                    };
                    let seconds_left = {
                        let left = left.clone();
                        Signal::derive(move || (left().unwrap_or(0.0) / 1000.0).ceil() as u32)
                    };
                    let fraction = Signal::derive(fraction);
                    let label = match seconds {
                        Some(seconds) => format!("{} for {seconds}s", action.label),
                        None => action.label.clone(),
                    };
                    let said = action.label.clone();
                    let spoken = action.label.clone();
                    let closed_label = label.clone();
                    view! {
                        <button
                            type="button"
                            class="add"
                            class:join-open=is_open
                            class:join-waiting=is_busy
                            aria-busy=move || is_busy.get().to_string()
                            disabled=move || sending.get().is_some()
                            aria-label=move || if is_open.get() {
                                format!(
                                    "{spoken} is open, {} seconds left. Press to close it now.",
                                    seconds_left.get(),
                                )
                            } else {
                                closed_label.clone()
                            }
                            on:click=move |_| {
                                let id = id.clone();
                                let action_id = action_id.clone();
                                let closing_it = is_open.get_untracked();
                                let asked_of = asked_of.clone();
                                let forms = forms.clone();
                                sending.set(Some(action_id.clone()));
                                spawn_local(async move {
                                    let asked = if closing_it {
                                        crate::api::stop_action(&id, &action_id).await
                                    } else {
                                        crate::api::trigger_action(&id, &action_id).await
                                    };
                                    match asked {
                                        // Asked for, not yet so: the button keeps turning
                                        // until the extension says the network really is
                                        // open (or shut), which is also where the time left
                                        // comes from. Zigbee takes a moment over it.
                                        Ok(()) if timed => {
                                            trouble.set(None);
                                            if !confirmed(live, &id, &action_id, !closing_it).await {
                                                trouble.set(Some(format!(
                                                    "{asked_of} has not yet confirmed that it {}. Confirmation can be delayed.",
                                                    if closing_it { "closed" } else { "opened" },
                                                )));
                                            }
                                        }
                                        Ok(()) => {
                                            trouble.set(None);
                                            forms.forget_done();
                                            crate::refresh(live);
                                        }
                                        Err(why) => trouble.set(Some(why)),
                                    }
                                    sending.set(None);
                                });
                            }
                        >
                            {move || if is_open.get() && is_busy.get() {
                                view! {
                                    <span class="join-wait" aria-hidden="true"></span>
                                    "Closing…"
                                }
                                    .into_any()
                            } else if is_open.get() {
                                view! {
                                    <svg class="join-ring" viewBox="0 0 24 24" aria-hidden="true">
                                        <circle class="join-ring-track" cx="12" cy="12" r="9" />
                                        <circle
                                            class="join-ring-left"
                                            cx="12" cy="12" r="9" pathLength="1"
                                            style:stroke-dashoffset=move || format!("{:.4}", 1.0 - fraction.get())
                                        />
                                    </svg>
                                    <span class="join-words">
                                        <span class="join-word-open">{format!("{said} is open")}</span>
                                        <span class="join-word-close">"Close now"</span>
                                    </span>
                                    <span class="join-time">
                                        {move || {
                                            let left = seconds_left.get();
                                            format!("{}:{:02}", left / 60, left % 60)
                                        }}
                                    </span>
                                }
                                    .into_any()
                            } else if is_busy.get() {
                                view! {
                                    <span class="join-wait" aria-hidden="true"></span>
                                    {if timed { "Opening…" } else { "Working…" }}
                                }
                                    .into_any()
                            } else {
                                label.clone().into_any()
                            }}
                        </button>
                    }
                })
                .collect_view()}
            {not_yet}
        </div>
    }
        .into_any()
}

/// What an action's form holds: the way picked, what's typed, whether it's waiting, and how it
/// went. Kept by the add-device screen rather than by the form, which is drawn again whenever
/// its extension changes; and a way that changes settings restarts the extension, so the answer
/// comes back to a form drawn after the one that asked.
#[derive(Clone)]
pub(crate) struct FormState {
    chosen: RwSignal<String>,
    /// One box per field id, shared by the ways that ask for it: switching ways keeps the code.
    typed: BTreeMap<String, RwSignal<String>>,
    sending: RwSignal<bool>,
    trouble: RwSignal<Option<String>>,
    /// How it went, once it's done.
    done: RwSignal<Option<String>>,
    /// The code to scan, and what to do with it, while the action waits for that.
    scan: RwSignal<Option<crate::api::ActionAnswer>>,
    /// Counts the presses and the cancels, so an answer to one that was cancelled is left out.
    round: RwSignal<u32>,
    /// The settings its ways change, once read from the catalog.
    rows: RwSignal<Option<crate::settings_form::SettingRows>>,
}

impl FormState {
    fn new(id: &ExtensionId, action: &crate::api::ProtocolActionInfo) -> Self {
        let ways = &action.ways;
        let state = Self {
            chosen: RwSignal::new(ways.first().map(|way| way.id.clone()).unwrap_or_default()),
            typed: ways
                .iter()
                .flat_map(|way| way.fields.iter())
                .map(|field| (field.id.clone(), RwSignal::new(String::new())))
                .collect(),
            sending: RwSignal::new(false),
            trouble: RwSignal::new(None),
            done: RwSignal::new(None),
            scan: RwSignal::new(None),
            round: RwSignal::new(0),
            rows: RwSignal::new(None),
        };
        // The settings a way changes come from the catalog, which has the schema and what's
        // saved.
        if ways.iter().any(|way| !way.settings.is_empty()) {
            let wanted = id.to_string();
            let keys: Vec<String> = ways
                .iter()
                .flat_map(|way| way.settings.iter().cloned())
                .collect();
            let (rows, trouble) = (state.rows, state.trouble);
            spawn_local(async move {
                match crate::api::fetch_catalog().await {
                    Ok(catalog) => {
                        if let Some(entry) = catalog.into_iter().find(|entry| entry.id == wanted)
                            && let Some(schema) = entry.config_schema
                        {
                            rows.set(Some(crate::settings_form::SettingRows::new(
                                &schema,
                                &entry.settings,
                                &entry.secrets_set,
                                &keys,
                            )));
                        }
                    }
                    Err(why) => trouble.set(Some(why)),
                }
            });
        }
        state
    }
}

/// The add-device screen's action forms, by action id, made under the screen's own owner so
/// they last as long as it does.
#[derive(Clone)]
pub(crate) struct ActionForms {
    owner: Owner,
    forms: StoredValue<BTreeMap<String, FormState>>,
}

impl ActionForms {
    pub(crate) fn new() -> Self {
        Self {
            owner: Owner::current().unwrap_or_default(),
            forms: StoredValue::new(BTreeMap::new()),
        }
    }

    pub(crate) fn of(
        &self,
        id: &ExtensionId,
        action: &crate::api::ProtocolActionInfo,
    ) -> FormState {
        if let Some(state) = self
            .forms
            .with_value(|forms| forms.get(&action.id).cloned())
        {
            return state;
        }
        let state = self.owner.with(|| FormState::new(id, action));
        self.forms.update_value(|forms| {
            forms.insert(action.id.clone(), state.clone());
        });
        state
    }

    /// Leaves out how the forms went, once a button did something after them: "Signed in" isn't
    /// true any more after signing out.
    fn forget_done(&self) {
        self.forms.with_value(|forms| {
            for state in forms.values() {
                state.done.try_set(None);
            }
        });
    }

    /// Whether this action's form has something to show even when the extension doesn't offer
    /// the action: it's waiting for its answer, through the extension's restart, or the answer
    /// was why it failed (the extension stopped with the new settings, say) or how it went (a
    /// sign-in, which isn't offered again).
    fn holding(&self, action_id: &str) -> bool {
        self.forms.with_value(|forms| {
            forms.get(action_id).is_some_and(|state| {
                state.sending.get_untracked()
                    || state.trouble.with_untracked(Option::is_some)
                    || state.done.with_untracked(Option::is_some)
            })
        })
    }
}

/// An action with ways — Matter's "Add with a pairing code". A choice of way when there's more
/// than one, the settings that way changes (Bluetooth and Wi-Fi for a new device), its fields,
/// and the button. The press saves the settings, waits for the extension to start again with
/// them, and then for its answer, which for adding a device takes a while. A refusal is shown
/// under the form and what was typed is kept so it can be corrected; success clears the fields
/// and reads the home again, which is where the new device shows up.
#[component]
pub(crate) fn ActionForm(
    id: ExtensionId,
    action: crate::api::ProtocolActionInfo,
    /// What's in it, kept by the screen (`ActionForms`).
    state: FormState,
    /// Whether the extension offers it now. Not once a sign-in worked: then only how it went is
    /// shown.
    offered: bool,
) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let ways = action.ways.clone();
    let FormState {
        chosen,
        typed,
        sending,
        trouble,
        done,
        scan,
        round,
        rows,
    } = state;
    if !offered && done.with_untracked(Option::is_some) {
        return view! {
            <p class="small" role="status">{move || done.get()}</p>
        }
        .into_any();
    }

    let way_of = {
        let ways = ways.clone();
        move |picked: &str| ways.iter().find(|way| way.id == picked).cloned()
    };
    let send = {
        let typed = typed.clone();
        let way_of = way_of.clone();
        let action_id = action.id.clone();
        move || {
            if sending.get_untracked() {
                return;
            }
            let Some(way) = way_of(&chosen.get_untracked()) else {
                return;
            };
            let mut fields = BTreeMap::new();
            for field in &way.fields {
                let text = typed
                    .get(&field.id)
                    .map(|value| value.get_untracked())
                    .unwrap_or_default();
                // A password can begin or end with a space.
                let text = if field.secret {
                    text
                } else {
                    text.trim().to_owned()
                };
                if text.trim().is_empty() {
                    trouble.set(Some(format!("Fill in \"{}\" first.", field.label)));
                    return;
                }
                fields.insert(field.id.clone(), text);
            }
            let settings = match rows.with_untracked(|rows| {
                rows.as_ref()
                    .map(|rows| rows.changed(&way.settings))
                    .unwrap_or_else(|| Ok(serde_json::Map::new()))
            }) {
                Ok(settings) => settings,
                Err(why) => {
                    trouble.set(Some(why));
                    return;
                }
            };
            let request = crate::api::ActionRequest {
                way: way.id.clone(),
                fields,
                settings,
            };
            let id = id.clone();
            let action_id = action_id.clone();
            let typed = typed.clone();
            sending.set(true);
            round.update(|round| *round += 1);
            let mine = round.get_untracked();
            // Neither cancelled nor gone with the screen.
            let current = move || round.try_get_untracked() == Some(mine);
            done.set(None);
            trouble.set(None);
            spawn_local(async move {
                let mut answered = crate::api::trigger_action_with(&id, &action_id, &request).await;
                // A code to scan is shown and asked about until it's answered without one.
                while let Ok(answer) = &answered
                    && answer.qr.is_some()
                {
                    if !current() {
                        return;
                    }
                    scan.set(Some(answer.clone()));
                    answered = crate::api::wait_for_action(&id, &action_id, &request.way).await;
                }
                if !current() {
                    return;
                }
                scan.set(None);
                match answered {
                    Ok(answer) => {
                        for value in typed.values() {
                            value.set(String::new());
                        }
                        rows.try_with_untracked(|rows| {
                            if let Some(rows) = rows {
                                rows.saved();
                            }
                        });
                        done.set(Some(answer.text.unwrap_or_else(|| {
                            "Done. It is listed under the found devices.".to_owned()
                        })));
                        crate::refresh(live);
                    }
                    Err(why) => trouble.set(Some(why)),
                }
                sending.set(false);
            });
        }
    };

    let picker = (ways.len() > 1).then(|| {
        let options = ways
            .iter()
            .map(|way| (way.id.clone(), way.label.clone()))
            .collect();
        crate::choices::choices(
            action.label.clone(),
            options,
            move || Some(chosen.get()),
            move || sending.get(),
            move |picked| {
                chosen.set(picked);
                trouble.set(None);
                done.set(None);
            },
        )
    });
    let way_hint = {
        let way_of = way_of.clone();
        move || {
            way_of(&chosen.get())
                .and_then(|way| way.hint)
                .map(|hint| view! { <p class="muted small">{hint}</p> })
        }
    };
    let way_settings = {
        let way_of = way_of.clone();
        move || {
            let way = way_of(&chosen.get())?;
            if way.settings.is_empty() {
                return None;
            }
            Some(match rows.get() {
                Some(rows) => view! {
                    <div class="action-settings">{rows.view(&way.settings)}</div>
                }
                .into_any(),
                None => view! { <p class="muted small">"Reading its settings…"</p> }.into_any(),
            })
        }
    };
    let way_fields = {
        let way_of = way_of.clone();
        let typed = typed.clone();
        move || {
            let way = way_of(&chosen.get())?;
            let asks_password = way.fields.iter().any(|field| field.secret);
            Some(
                way.fields
                    .into_iter()
                    .map(|field| {
                        let secret = field.secret;
                        let value = typed.get(&field.id).copied().unwrap_or_default();
                        let placeholder = field
                            .placeholder
                            .clone()
                            .unwrap_or_else(|| field.label.clone());
                        view! {
                            <label class="settings-field">
                                <span>{field.label.clone()}</span>
                                <input
                                    type=if secret { "password" } else { "text" }
                                    // The one here before a password is who it belongs to, which
                                    // is what a password manager looks for.
                                    autocomplete=match (secret, asks_password) {
                                        (true, _) => "current-password",
                                        (false, true) => "username",
                                        (false, false) => "off",
                                    }
                                    autocapitalize="none"
                                    spellcheck="false"
                                    placeholder=placeholder
                                    prop:value=value
                                    disabled=move || sending.get()
                                    on:input:target=move |ev| value.set(ev.target().value())
                                />
                                {field.hint.clone().map(|hint| view! {
                                    <span class="settings-help">{hint}</span>
                                })}
                            </label>
                        }
                    })
                    .collect_view(),
            )
        }
    };
    let label = action.label.clone();
    view! {
        <form
            class="action-form"
            on:submit=move |ev| {
                ev.prevent_default();
                send();
            }
        >
            {picker}
            {way_hint}
            {way_settings}
            {way_fields}
            {move || scan.get().map(|answer| view! {
                <div class="action-scan">
                    {answer.text.map(|text| view! { <p role="status">{text}</p> })}
                    {answer.qr.map(|code| crate::qr::view(&code))}
                    <button
                        type="button"
                        class="quiet-button"
                        on:click=move |_| {
                            round.update(|round| *round += 1);
                            scan.set(None);
                            sending.set(false);
                        }
                    >
                        "Cancel"
                    </button>
                </div>
            })}
            <button
                type="submit"
                class="primary"
                hidden=move || scan.with(Option::is_some)
                class:join-waiting=move || sending.get()
                aria-busy=move || sending.get().to_string()
                disabled=move || sending.get()
            >
                {move || if sending.get() {
                    view! {
                        <span class="join-wait" aria-hidden="true"></span>
                        "Working…"
                    }
                        .into_any()
                } else {
                    label.clone().into_any()
                }}
            </button>
            {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
            {move || done.get().map(|text| view! {
                <p class="muted small" role="status">{text}</p>
            })}
        </form>
    }
    .into_any()
}

/// Signing in to a vendor's account, or out of it, at the top of the extension's settings.
/// Nothing for an extension without either.
#[component]
pub(crate) fn AccountActions(id: ExtensionId) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let forms = ActionForms::new();
    let closing = RwSignal::new(BTreeMap::new());
    // Only what these buttons are drawn from: a reading that changes elsewhere in the home must
    // not draw the form again while someone types a password.
    let extension = Memo::new({
        let id = id.clone();
        move |_| {
            live.home.with(|home| {
                let (_, extension) = home.extensions.iter().find(|(known, _)| **known == id)?;
                let mut extension = extension.clone();
                extension.open_actions.clear();
                extension
                    .actions
                    .retain(|action| action.place == irori_types::ActionPlace::Account);
                (!extension.actions.is_empty()).then_some(extension)
            })
        }
    });
    move || {
        extension.get().map(|extension| {
            view! {
                <div class="settings-account">
                    <ProtocolActions
                        id=id.clone()
                        extension=extension
                        closing=closing
                        forms=forms.clone()
                        account=true
                    />
                </div>
            }
        })
    }
}

/// Waits for an extension to say its action is open (or no longer is), reading the home again
/// until it does. `false` when it hasn't within [`CONFIRM_WITHIN`]: asked, but not confirmed.
async fn confirmed(live: crate::Live, id: &ExtensionId, action_id: &str, open: bool) -> bool {
    /// Zigbee2MQTT answers in well under a second on a healthy stick; this is for a slow one.
    const CONFIRM_WITHIN: std::time::Duration = std::time::Duration::from_secs(8);
    const EVERY: std::time::Duration = std::time::Duration::from_millis(250);
    let mut waited = std::time::Duration::ZERO;
    loop {
        if let Ok(fetched) = crate::api::fetch_home().await {
            let is_open = fetched
                .extensions
                .iter()
                .find(|(known, _)| *known == id)
                .is_some_and(|(_, extension)| extension.open_actions.contains_key(action_id));
            if fetched != live.home.get_untracked() {
                live.home.set(fetched);
            }
            if is_open == open {
                return true;
            }
        }
        if waited >= CONFIRM_WITHIN {
            return false;
        }
        gloo_timers::future::sleep(EVERY).await;
        waited += EVERY;
    }
}

/// Whether an `iot_class` means the devices are reached through a vendor's cloud.
fn is_cloud(iot_class: &Option<String>) -> bool {
    iot_class
        .as_deref()
        .is_some_and(|class| class.starts_with("cloud_"))
}

/// Plain words for an `iot_class`: where the device's brain is and what it needs.
fn how(iot_class: &Option<String>) -> &'static str {
    match iot_class.as_deref() {
        Some("local_push") => "local · pushes",
        Some("local_polling") => "local · polled",
        Some("cloud_push") => "cloud · pushes",
        Some("cloud_polling") => "cloud · polled",
        Some("assumed_state") => "no feedback",
        _ => "unknown",
    }
}

/// A row's way into its own last 24 hours (`history.rs` keeps which are open).
#[derive(Debug, Clone, Copy)]
pub struct Unroll {
    pub open: Signal<bool>,
    pub toggle: Callback<()>,
}

/// The call to open a row's history, where the eye already is. A reading *is* the thing to ask
/// about, so for sensors the reading itself is the button; a light or switch's control is for
/// switching, so there the button is the chevron beside it.
pub(crate) fn unrolling(entity: &Entity, control: AnyView, unroll: Option<Unroll>) -> AnyView {
    let Some(Unroll { open, toggle }) = unroll else {
        return control;
    };
    let expanded = move || open.get().to_string();
    let chevron = view! { <span class="unroll-mark" aria-hidden="true"></span> };
    let hint = view! { <span class="visually-hidden">" — last 24 hours"</span> };
    match entity.capabilities {
        Capabilities::Sensor(_)
        | Capabilities::BinarySensor(_)
        | Capabilities::Event(_)
        | Capabilities::DeviceTracker(_)
        | Capabilities::Schedule(_)
        | Capabilities::Image(_)
        | Capabilities::Weather(_)
        | Capabilities::Calendar(_) => view! {
            <button
                type="button"
                class="unroll reading-unroll"
                class:open=move || open.get()
                title="Last 24 hours"
                aria-expanded=expanded
                on:click=move |event| {
                    if !crate::gesture::swallow_click(&event) {
                        toggle.run(());
                    }
                }
                on:pointerdown=|event| crate::gesture::pull_down(&event)
                on:pointermove=move |event| pull(&event, open, toggle)
                on:pointerup=|event| crate::gesture::pull_up(&event)
                on:pointercancel=|event| crate::gesture::pull_up(&event)
            >
                {control}
                {hint}
                {chevron}
            </button>
        }
        .into_any(),
        Capabilities::Light(_)
        | Capabilities::Switch(_)
        | Capabilities::Number(_)
        | Capabilities::Select(_)
        | Capabilities::Text(_)
        | Capabilities::Button(_)
        | Capabilities::Scene(_)
        | Capabilities::Cover(_)
        | Capabilities::Lock(_)
        | Capabilities::AlarmControlPanel(_)
        | Capabilities::Date(_)
        | Capabilities::Time(_)
        | Capabilities::Datetime(_)
        | Capabilities::Vacuum(_)
        | Capabilities::LawnMower(_)
        | Capabilities::Timer(_)
        | Capabilities::Fan(_)
        | Capabilities::Valve(_)
        | Capabilities::Siren(_)
        | Capabilities::Climate(_)
        | Capabilities::WaterHeater(_)
        | Capabilities::Humidifier(_)
        | Capabilities::MediaPlayer(_)
        | Capabilities::Camera(_)
        | Capabilities::Notify(_)
        | Capabilities::Remote(_)
        | Capabilities::Todo(_)
        | Capabilities::Update(_) => view! {
            {control}
            <button
                type="button"
                class="unroll"
                class:open=move || open.get()
                title="Last 24 hours"
                aria-label=format!("{} — last 24 hours", entity.name)
                aria-expanded=expanded
                on:click=move |event| {
                    if !crate::gesture::swallow_click(&event) {
                        toggle.run(());
                    }
                }
                on:pointerdown=|event| crate::gesture::pull_down(&event)
                on:pointermove=move |event| pull(&event, open, toggle)
                on:pointerup=|event| crate::gesture::pull_up(&event)
                on:pointercancel=|event| crate::gesture::pull_up(&event)
            >
                {chevron}
            </button>
        }
        .into_any(),
    }
}

/// A pull on a history handle: down opens the drawer, up closes it.
fn pull(event: &ev::PointerEvent, open: Signal<bool>, toggle: Callback<()>) {
    if let Some(down) = crate::gesture::pull_move(event)
        && down != open.get_untracked()
    {
        toggle.run(());
    }
}
