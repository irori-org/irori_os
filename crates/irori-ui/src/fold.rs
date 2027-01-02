//! A row that folds open: a heading that says what's inside and how it stands, and a drawer
//! that rolls down under it.
//!
//! One shape for everything on the page that opens in place — a group of devices, a section of
//! Settings, a floor — so they all open the same way: the chevron turns, and the drawer grows
//! from nothing to exactly its content's height (`.drawer`, as an entity's history does).
//!
//! The drawer's content is always there, folded or not, so it can roll both ways and so
//! anything being typed in it survives being folded away; while folded it is `inert`, so nobody
//! tabs into what they can't see.

use leptos::html::Div;
use leptos::prelude::*;
use web_sys::js_sys::{Array, Function, Object, Reflect};
use web_sys::wasm_bindgen::{JsCast, JsValue};

/// What a fold's heading says.
pub struct Head {
    /// An icon before the title, if this kind of row has one.
    pub icon: Option<AnyView>,
    pub title: AnyView,
    /// How what's inside stands, after the title and quieter: a count, a version, a model.
    pub state: Option<AnyView>,
    /// Buttons that act on the row itself. Beside the heading's button rather than in it: a
    /// button can't hold another.
    pub actions: Option<AnyView>,
}

/// `open` is read whenever the row paints; `toggle` is the heading being clicked.
pub fn fold(
    id: Option<String>,
    head: Head,
    open: Signal<bool>,
    toggle: impl Fn() + 'static,
    body: AnyView,
) -> AnyView {
    draw(id, head, open, toggle, body, NodeRef::new())
}

/// The same in the middle of a page, where a row of its own would be too much: a chevron and a few
/// words. It opens and closes itself.
pub fn quiet_fold(class: &'static str, words: String, heading: bool, body: AnyView) -> AnyView {
    let open = RwSignal::new(false);
    view! {
        <div class=format!("quiet-fold {class}") class:open=move || open.get()>
            <button
                type="button"
                class="quiet-fold-toggle"
                class:entity-group=heading
                aria-expanded=move || open.get().to_string()
                on:click=move |_| open.update(|open| *open = !*open)
            >
                <span class="chevron" aria-hidden="true"></span>
                {words}
            </button>
            <div class="drawer" class:open=move || open.get() inert=move || (!open.get()).then_some("")>
                <div class="drawer-inner">{body}</div>
            </div>
        </div>
    }
    .into_any()
}

/// A fold that holds a list: its rows slide out from under the heading and back ([`slide`]).
pub fn fold_of_rows(
    head: Head,
    open: Signal<bool>,
    toggle: impl Fn() + 'static,
    body: AnyView,
) -> AnyView {
    let drawer = NodeRef::<Div>::new();
    let sliding = StoredValue::new_local(Vec::<JsValue>::new());
    Effect::new(move |was: Option<bool>| {
        let now = open.get();
        if was.is_some_and(|was| was != now)
            && let Some(drawer) = drawer.get_untracked()
        {
            slide(&drawer, now, sliding);
        }
        now
    });
    draw(None, head, open, toggle, body, drawer)
}

/// How long rows take to slide over `way` pixels: longer over more, so they can be followed.
fn pace(way: f64) -> f64 {
    (180.0 + way * 0.5).min(450.0)
}

/// Slides a list's rows out from under its heading, or back under it. Only what fits on the
/// screen slides, with the first rows in it: all of a long list in the same time would be a blur,
/// with its last rows first. The rest is below the screen, and is there at once.
///
/// The stylesheet gives the drawer its two ends. This is what is drawn between them, so a browser
/// that can't is left with the right one.
fn slide(
    drawer: &web_sys::HtmlElement,
    open: bool,
    sliding: StoredValue<Vec<JsValue>, LocalStorage>,
) {
    let Some(rows) = drawer.first_element_child() else {
        return;
    };
    let edge = drawer.get_bounding_client_rect();
    let all = rows.get_bounding_client_rect().height();
    let screen = window()
        .inner_height()
        .ok()
        .and_then(|height| height.as_f64())
        .unwrap_or(all);
    let way = all.min(screen - edge.top());
    let before = sliding.try_update_value(std::mem::take).unwrap_or_default();
    let halfway = before
        .iter()
        .any(|one| Reflect::get(one, &"playState".into()).is_ok_and(|state| state == "running"));
    // Turned round half way, it goes back from where it is.
    let from = match (halfway, open) {
        (true, _) => edge.height().min(way),
        (false, true) => 0.0,
        (false, false) => way,
    };
    for one in &before {
        call(one, "cancel", &Array::new());
    }
    if way < 1.0 || crate::count::still() {
        return;
    }
    let to = if open { way } else { 0.0 };
    let timing = object(&[
        ("duration", pace(way).into()),
        ("easing", "cubic-bezier(.3, 0, .1, 1)".into()),
    ]);
    let frames = |property: &str, from: String, to: String| {
        Array::of2(
            &object(&[(property, from.into())]),
            &object(&[(property, to.into())]),
        )
    };
    // The rows are held to the drawer's lower edge. Moved down by what doesn't fit, it is the
    // first of them that are seen.
    let past = format!("0 {}px", all - way);
    let seen = frames("translate", past.clone(), past);
    let edge = frames("height", format!("{from}px"), format!("{to}px"));
    sliding.set_value(
        [
            call(&rows, "animate", &Array::of2(&seen, &timing)),
            call(drawer, "animate", &Array::of2(&edge, &timing)),
        ]
        .into_iter()
        .flatten()
        .collect(),
    );
}

fn object(entries: &[(&str, JsValue)]) -> Object {
    let object = Object::new();
    for (name, value) in entries {
        let _ = Reflect::set(&object, &(*name).into(), value);
    }
    object
}

/// A method called by name: it needs no more of web-sys than this.
fn call(on: &JsValue, method: &str, with: &Array) -> Option<JsValue> {
    let method = Reflect::get(on, &method.into()).ok()?;
    method.dyn_ref::<Function>()?.apply(on, with).ok()
}

fn draw(
    id: Option<String>,
    head: Head,
    open: Signal<bool>,
    toggle: impl Fn() + 'static,
    body: AnyView,
    drawer: NodeRef<Div>,
) -> AnyView {
    view! {
        <div class="fold-row" class:open=move || open.get() id=id>
            <div class="fold-head">
                <button
                    type="button"
                    class="fold-toggle"
                    aria-expanded=move || open.get().to_string()
                    on:click=move |_| toggle()
                >
                    <span class="chevron" aria-hidden="true"></span>
                    {head.icon}
                    <span class="fold-title">{head.title}</span>
                    {head.state.map(|state| view! { <span class="fold-state">{state}</span> })}
                </button>
                {head.actions.map(|actions| view! { <div class="fold-actions">{actions}</div> })}
            </div>
            <div node_ref=drawer class="drawer" class:open=move || open.get() inert=move || (!open.get()).then_some("")>
                <div class="drawer-inner">{body}</div>
            </div>
        </div>
    }
    .into_any()
}
