//! The Automations page (`docs/specs/flows.md`): runs inside Irori's shell, in a sandboxed frame,
//! and talks to it — and through it to the engine — over the bridge (irori-ui-kit).
//!
//! Two views: the list of flows, and a flow's editor (canvas, palette, and a panel for the
//! selected node, runs, tests, "why didn't it fire?", and versions). Where you are lives in the
//! address after `#`, so the shell's back button and deep links work.

mod api;
mod calls;
mod canvas;
mod checks;
mod clock_forms;
mod editor;
mod ha_report;
mod inspector;
mod list;
mod live;
mod model;
mod panels;
mod time;
mod triggers;
mod widgets;
mod windows;

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::time::Duration;

use irori_types::{Device, Entity, EntityId, EntityKind, EntityState};
use irori_ui_kit::page::{Bridge, Event, apply_theme};
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;

thread_local! {
    static BRIDGE: OnceCell<Bridge> = const { OnceCell::new() };
    /// The latest flow the assistant suggested, for whichever editor is open.
    static INCOMING: OnceCell<RwSignal<Option<serde_json::Value>>> = const { OnceCell::new() };
    /// The suggestion last drawn. The same JSON again — a stream read twice, or this page
    /// opened again — must not undo Discard or wipe an edit.
    static SHOWN: OnceCell<StoredValue<Option<serde_json::Value>>> = const { OnceCell::new() };
}

/// The suggestion signal, once [`App`] has made it.
pub(crate) fn incoming_flow() -> Option<RwSignal<Option<serde_json::Value>>> {
    INCOMING.with(|cell| cell.get().copied())
}

/// Whether this exact suggestion was already drawn.
pub(crate) fn flow_already_shown(value: &serde_json::Value) -> bool {
    SHOWN.with(|cell| {
        cell.get()
            .is_some_and(|shown| shown.with_value(|kept| kept.as_ref() == Some(value)))
    })
}

/// Lets the same suggestion be drawn again, after Discard put the flow back.
pub(crate) fn forget_flow() {
    if let Some(shown) = SHOWN.with(|cell| cell.get().copied()) {
        shown.set_value(None);
    }
}

/// Remembers a suggestion only after the editor actually drew it.
pub(crate) fn remember_flow(value: serde_json::Value) {
    if let Some(shown) = SHOWN.with(|cell| cell.get().copied()) {
        shown.set_value(Some(value));
    }
}

/// The page's line to the shell.
pub fn bridge() -> Bridge {
    BRIDGE.with(|cell| {
        cell.get_or_init(|| {
            Bridge::connect(|event| match event {
                Event::Theme(theme) => apply_theme(&theme),
                // Back and forward are steps the browser already has: another one here would lead
                // Back to the page that was just left.
                Event::Path(path) => {
                    let _ = window().location().replace(&format!("#/{path}"));
                }
                Event::Flow(flow) => {
                    if let Some(incoming) = INCOMING.with(|cell| cell.get().copied()) {
                        incoming.set(Some(flow));
                    }
                }
            })
        })
        .clone()
    })
}

/// Says what is on show, for the shell's Ask to be about it: `{ id, new, name }` for a flow, or
/// null for nothing of its own.
pub(crate) fn about(flow: serde_json::Value) {
    let asks = expect_context::<ShellAsks>();
    spawn_local(async move {
        let heard = bridge().call("about", flow).await.is_ok();
        if asks
            .0
            .try_get_untracked()
            .is_some_and(|was| was != Some(heard))
        {
            asks.0.set(Some(heard));
        }
    });
}

/// Whether the shell has an Ask of its own, which it does when it takes what [`about`] says. An
/// older Irori refuses that, and the editor then draws the button. `None` until it has answered.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ShellAsks(pub RwSignal<Option<bool>>);

/// Where the page is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    List,
    Flow(String),
    New,
}

impl Route {
    fn parse(path: &str) -> Self {
        let path = path.trim_start_matches('#').trim_start_matches('/');
        match path.split('/').collect::<Vec<_>>().as_slice() {
            ["flows", id, ..] if !id.is_empty() => Self::Flow((*id).to_owned()),
            ["new"] => Self::New,
            _ => Self::List,
        }
    }

    fn path(&self) -> String {
        match self {
            Self::List => String::new(),
            Self::Flow(id) => format!("flows/{id}"),
            Self::New => "new".into(),
        }
    }
}

fn set_hash(path: &str) {
    let _ = window().location().set_hash(&format!("/{path}"));
}

/// Goes to `route`, and tells the shell so its address bar follows.
pub fn go(route: Route) {
    let path = route.path();
    set_hash(&path);
    spawn_local(async move { bridge().navigate(&path).await });
}

/// The home as the page knows it: what exists and what it's doing. Refreshed every couple of
/// seconds while the page is open.
#[derive(Debug, Clone, Copy)]
pub struct Home {
    pub entities: RwSignal<Vec<Entity>>,
    pub devices: RwSignal<Vec<Device>>,
    /// Each extension's name by its id.
    pub extensions: RwSignal<BTreeMap<String, String>>,
    pub states: RwSignal<BTreeMap<EntityId, EntityState>>,
    /// The texts each text sensor has reported over the last day, as they're asked for.
    pub seen: RwSignal<BTreeMap<EntityId, Vec<String>>>,
}

impl Home {
    /// The device's name, to read before the entity's own in a list: "Hall lamp – Brightness".
    /// Empty when there's no device, or when the entity's name already says it: an entity that
    /// is its device's main feature goes by the device's name.
    pub fn device_before(&self, entity: &Entity) -> String {
        let Some(device_id) = &entity.device_id else {
            return String::new();
        };
        let device = self.devices.with(|devices| {
            devices
                .iter()
                .find(|device| &device.id == device_id)
                .map(|device| device.name.to_string())
        });
        let own = entity.name.to_string().to_lowercase();
        device
            .filter(|device| !own.starts_with(&device.to_lowercase()))
            .unwrap_or_default()
    }

    /// The extension that brought in an entity's device, by name ("Home Assistant"): what
    /// tells apart a device reached two ways. Empty for an entity with no device.
    pub fn brought_in_by(&self, entity: &Entity) -> String {
        let Some(device_id) = &entity.device_id else {
            return String::new();
        };
        let protocol = self.devices.with(|devices| {
            devices
                .iter()
                .find(|device| &device.id == device_id)
                .map(|device| device.protocol.to_string())
        });
        let Some(protocol) = protocol else {
            return String::new();
        };
        self.extensions
            .with(|names| names.get(&protocol).cloned())
            .unwrap_or(protocol)
    }

    /// A person's name for an entity: its own, or its id.
    pub fn name(&self, id: &EntityId) -> String {
        self.entities.with_untracked(|entities| {
            entities
                .iter()
                .find(|entity| &entity.id == id)
                .map(|entity| entity.name.to_string())
                .unwrap_or_else(|| id.to_string())
        })
    }

    /// Every text `entity` can say, when it lists them. Otherwise the texts it has reported over
    /// the last day, newest first, and its text now: the values a condition or trigger on it can
    /// usefully name. Asked for the first time it's wanted; the answer arrives a moment later.
    pub fn texts(&self, entity: &EntityId) -> Vec<String> {
        // A sensor that lists what it can say needs no guessing from its history.
        let declared = self.entities.with_untracked(|entities| {
            entities.iter().find(|e| &e.id == entity).and_then(|e| {
                e.capabilities
                    .text_options()
                    .map(|options| options.to_vec())
            })
        });
        if let Some(mut options) = declared {
            // A new "changes to" or "is" starts on the first of these. Playing is the one
            // a person means when they pick a TV or a speaker.
            if entity.kind() == EntityKind::MediaPlayer
                && let Some(index) = options.iter().position(|text| text == "playing")
                && index != 0
            {
                let playing = options.remove(index);
                options.insert(0, playing);
            }
            return options;
        }
        let seen = self.seen;
        let known = seen.with(|seen| seen.get(entity).cloned());
        let mut texts = known.unwrap_or_else(|| {
            seen.update_untracked(|seen| {
                seen.insert(entity.clone(), Vec::new());
            });
            let entity = entity.clone();
            spawn_local(async move {
                let Ok(states) = bridge().history::<Vec<EntityState>>(entity.as_str()).await else {
                    return;
                };
                let mut texts: Vec<String> = Vec::new();
                for state in states.iter().rev() {
                    if let Some(irori_types::State::Sensor(sensor)) = &state.state
                        && let irori_types::SensorValue::Text(text) = &sensor.value
                        && !texts.contains(text)
                    {
                        texts.push(text.clone());
                    }
                }
                seen.try_update(|seen| {
                    seen.insert(entity, texts);
                });
            });
            Vec::new()
        });
        let now = self.states.with(|states| {
            states.get(entity).and_then(|state| match &state.state {
                Some(irori_types::State::Sensor(sensor)) => match &sensor.value {
                    irori_types::SensorValue::Text(text) => Some(text.clone()),
                    irori_types::SensorValue::Number(_) => None,
                },
                _ => None,
            })
        });
        if let Some(now) = now
            && !texts.contains(&now)
        {
            texts.insert(0, now);
        }
        texts
    }
}

#[derive(Deserialize)]
struct Registry {
    entities: Vec<Entity>,
    #[serde(default)]
    devices: Vec<Device>,
    /// Each extension's name by its id. Absent from an older Irori.
    #[serde(default)]
    extensions: BTreeMap<String, String>,
}

fn main() {
    // A bug shouldn't leave a blank frame: say what broke, on the page as well as the console.
    std::panic::set_hook(Box::new(|info| {
        console_error_panic_hook::hook(info);
        // Tell the shell too: the frame's own console is out of sight.
        if let Ok(Some(parent)) = window().parent() {
            let message =
                serde_json::json!({ "irori": 1, "id": 0, "op": "log", "args": info.to_string() });
            let _ = parent.post_message(&message.to_string().into(), "*");
        }
        if let Some(body) = document().body() {
            let note = document().create_element("div").ok();
            if let Some(note) = note {
                let _ = note.set_attribute(
                    "style",
                    "position:fixed;left:1rem;right:1rem;top:1rem;z-index:10;padding:.8rem 1rem;\
                     border:1px solid var(--error);border-radius:.5rem;background:var(--card);\
                     color:var(--error);font-size:.85rem",
                );
                note.set_text_content(Some(&format!(
                    "An error occurred on this page. Reload the page to continue. ({info})"
                )));
                let _ = body.append_child(&note);
            }
        }
    }));
    leptos::mount::mount_to_body(App);
}

#[component]
fn App() -> impl IntoView {
    // Before any child, and before the bridge is first used: a suggestion can arrive as the
    // page is still opening the flow it belongs to.
    let incoming = RwSignal::new(None::<serde_json::Value>);
    let shown = StoredValue::new(None::<serde_json::Value>);
    INCOMING.with(|cell| {
        let _ = cell.set(incoming);
    });
    SHOWN.with(|cell| {
        let _ = cell.set(shown);
    });

    let route = RwSignal::new(Route::parse(
        &window().location().hash().unwrap_or_default(),
    ));
    let listening = window_event_listener(leptos::ev::hashchange, move |_| {
        route.set(Route::parse(
            &window().location().hash().unwrap_or_default(),
        ));
    });
    on_cleanup(move || listening.remove());

    let home = Home {
        entities: RwSignal::new(Vec::new()),
        devices: RwSignal::new(Vec::new()),
        extensions: RwSignal::new(BTreeMap::new()),
        states: RwSignal::new(BTreeMap::new()),
        seen: RwSignal::new(BTreeMap::new()),
    };
    provide_context(home);
    let shell_asks = ShellAsks(RwSignal::new(None));
    provide_context(shell_asks);
    // The keys that open the assistant stay in this frame, so the shell is told of them.
    let asking = window_event_listener(leptos::ev::keydown, move |event| {
        if irori_ui_kit::keys::asks(&event) && shell_asks.0.get_untracked() == Some(true) {
            event.prevent_default();
            spawn_local(async {
                let _ = bridge().call("assistant", serde_json::Value::Null).await;
            });
        }
    });
    on_cleanup(move || asking.remove());
    provide_context(windows::Windows::start());
    let trouble = RwSignal::new(None::<String>);

    spawn_local(async move {
        match bridge().hello().await {
            Ok(hello) => {
                apply_theme(&hello.theme);
                if !hello.path.is_empty() && Route::parse(&hello.path) != route.get_untracked() {
                    set_hash(&hello.path);
                }
            }
            Err(error) => trouble.set(Some(error)),
        }
        loop {
            if let Ok(registry) = bridge().registry::<Registry>().await {
                if registry.entities != home.entities.get_untracked() {
                    home.entities.set(registry.entities);
                }
                if registry.devices != home.devices.get_untracked() {
                    home.devices.set(registry.devices);
                }
                if registry.extensions != home.extensions.get_untracked() {
                    home.extensions.set(registry.extensions);
                }
            }
            if let Ok(states) = bridge().states::<Vec<EntityState>>().await {
                let states: BTreeMap<EntityId, EntityState> = states
                    .into_iter()
                    .map(|state| (state.entity_id.clone(), state))
                    .collect();
                if states != home.states.get_untracked() {
                    home.states.set(states);
                }
            }
            gloo_timers::future::sleep(Duration::from_secs(2)).await;
        }
    });

    view! {
        {move || trouble.get().map(|why| view! {
            <div class="list"><div class="problems-box">
                "Open this page from Irori's sidebar: " {why}
            </div></div>
        })}
        {move || match route.get() {
            Route::List => {
                about(serde_json::Value::Null);
                view! { <list::List /> }.into_any()
            }
            Route::Flow(id) => view! { <editor::Editor id=id is_new=false /> }.into_any(),
            Route::New => view! { <editor::Editor id=String::new() is_new=true /> }.into_any(),
        }}
    }
}
