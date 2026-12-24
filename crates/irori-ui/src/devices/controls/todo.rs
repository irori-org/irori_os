//! A to-do list: how many items are left, a box to add one, and the items themselves to tick off,
//! each where the list allows it.

use irori_types::{Entity, State, TodoCapabilities, TodoItem};
use leptos::prelude::*;

use super::{UNKNOWN, tuck};
use crate::devices::Controls;

/// `3 to do`, or `Done` when nothing is left.
pub(crate) fn todo_words(open: u32) -> String {
    if open == 0 {
        "Done".to_owned()
    } else {
        format!("{open} to do")
    }
}

/// A list's row. Drawn once and kept, so an item being typed and an open list both stay as they
/// are while the list changes.
pub(crate) fn todo_control(
    entity: &Entity,
    capabilities: TodoCapabilities,
    state: Signal<Option<State>>,
    offline: Signal<bool>,
    controls: Controls,
) -> AnyView {
    let list = Memo::new(move |_| match state.get() {
        Some(State::Todo(list)) => Some(list),
        _ => None,
    });
    // `None` for a list that only says how many are left.
    let items = Memo::new(move |_| list.get().and_then(|list| list.items));
    let entity_id = entity.id.clone();
    let disable = {
        let entity_id = entity_id.clone();
        Signal::derive(move || {
            offline.get() || controls.busy.with(|busy| busy.contains(&entity_id))
        })
    };
    let ask = Callback::new(
        move |(action, data): (&'static str, Option<serde_json::Value>)| {
            controls.act.run((entity_id.clone(), action, data));
        },
    );

    let add = capabilities.add.then(|| {
        view! {
            <input
                class="text-control todo-add"
                type="text"
                aria-label=format!("Add to {}", entity.name)
                maxlength=irori_types::TODO_ITEM_MOST.to_string()
                placeholder="Add an item"
                disabled=move || disable.get()
                on:change:target=move |ev| {
                    let input = ev.target();
                    let item = input.value();
                    if item.trim().is_empty() {
                        return;
                    }
                    input.set_value("");
                    ask.run(("add_item", Some(serde_json::json!({ "item": item }))));
                }
            />
        }
    });

    let open = RwSignal::new(false);
    let any =
        Signal::derive(move || items.with(|items| items.as_ref().is_some_and(|i| !i.is_empty())));
    let show = view! {
        <button
            type="button"
            class="press"
            aria-expanded=move || if open.get() { "true" } else { "false" }
            on:click=move |_| open.update(|open| *open = !*open)
        >
            {move || if open.get() { "Hide items" } else { "Show items" }}
        </button>
    }
    .into_any();
    let shown = Signal::derive(move || open.get() && any.get());
    let row = move |item: TodoItem| todo_item(item, capabilities, disable, ask);
    let done = Memo::new(move |_| {
        items.with(|items| {
            items
                .as_ref()
                .is_some_and(|items| items.iter().any(|item| item.done))
        })
    });
    let clear = move || {
        (capabilities.remove && done.get()).then(|| {
            view! {
                <button
                    type="button"
                    class="press"
                    disabled=move || disable.get()
                    on:click=move |_| ask.run(("remove_completed_items", None))
                >
                    "Remove completed"
                </button>
            }
        })
    };
    view! {
        <>
            <span class="reading">
                {move || {
                    list.with(|list| {
                        list.as_ref().map_or_else(|| UNKNOWN.to_owned(), |list| todo_words(list.open))
                    })
                }}
            </span>
            {add}
            {tuck(show, any)}
            <div
                class="drawer todo-drawer"
                class:open=move || shown.get()
                inert=move || (!shown.get()).then_some("")
            >
                <div class="drawer-inner">
                    <ul class="todo-items">
                        <For
                            each=move || items.get().unwrap_or_default()
                            key=|item| (item.id.clone(), item.text.clone(), item.done)
                            children=row
                        />
                    </ul>
                    {clear}
                </div>
            </div>
        </>
    }
    .into_any()
}

fn todo_item(
    item: TodoItem,
    capabilities: TodoCapabilities,
    disable: Signal<bool>,
    ask: Callback<(&'static str, Option<serde_json::Value>)>,
) -> impl IntoView {
    let TodoItem { id, text, done } = item;
    let ticked = {
        let id = id.clone();
        move |ev: leptos::ev::Targeted<leptos::ev::Event, web_sys::HtmlInputElement>| {
            let status = if ev.target().checked() {
                "completed"
            } else {
                "needs_action"
            };
            // The box shows what the list says, not what was asked: it moves when the list does.
            ev.target().set_checked(done);
            ask.run((
                "update_item",
                Some(serde_json::json!({ "item": id, "status": status })),
            ));
        }
    };
    let remove = capabilities.remove.then(|| {
        view! {
            <button
                type="button"
                class="press"
                aria-label=format!("Remove {text}")
                disabled=move || disable.get()
                on:click=move |_| {
                    ask.run(("remove_item", Some(serde_json::json!({ "item": id }))));
                }
            >
                "Remove"
            </button>
        }
    });
    view! {
        <li class:done=done>
            <label>
                <input
                    type="checkbox"
                    prop:checked=done
                    disabled=move || !capabilities.update || disable.get()
                    on:change:target=ticked
                />
                <span>{text.clone()}</span>
            </label>
            {remove}
        </li>
    }
}
