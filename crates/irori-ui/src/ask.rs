//! Ask: the one button, in the same place on every page, that opens the chat about what is on
//! show.
//!
//! It stands at the foot of the sidebar. A page says what it is about ([`Asking::page`]): a
//! device, a floor, an automation. A page that says nothing is asked about as the whole home.
//! The chat names what it is about in its heading, and stays open from page to page, each thing
//! with a conversation of its own.

use irori_ui_kit::keys;
use leptos::ev;
use leptos::prelude::*;
use web_sys::wasm_bindgen::JsCast as _;

use crate::assistant::{Chat, Spark};
use crate::{Assistant, Session};

/// The longest name of a thing a heading takes. An extension's page says its own.
const LONGEST_TITLE: usize = 80;

/// What a chat is about.
#[derive(Debug, Clone, PartialEq)]
pub struct Subject {
    /// The conversation, as the server knows it: `device:<id>`, `automation:<id>`, `general`, …
    pub scope: String,
    /// As it follows "Ask about".
    pub title: String,
}

impl Subject {
    pub fn new(scope: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            scope: scope.into(),
            title: title.into(),
        }
    }

    /// The whole home: what is asked about where a page has nothing of its own.
    pub fn home() -> Self {
        Self::new("general", "your home")
    }

    fn heading(&self) -> String {
        format!("Ask about {}", self.title)
    }
}

/// What is asked about on a page that says it is about `said`. Settings and dashboards have
/// chats only an owner may hold (`docs/specs/access.md` §2.4): anybody else asks about the home.
fn subject(said: Option<&Subject>, owner: bool) -> Subject {
    said.filter(|said| owner || !owners_only(&said.scope))
        .cloned()
        .unwrap_or_else(Subject::home)
}

/// The same conversations as the server's `owners_only`.
fn owners_only(scope: &str) -> bool {
    matches!(scope, "settings" | "helpers" | "new-dashboard") || scope.starts_with("dashboard:")
}

/// The automation the Automations page says it shows: `{ id, new?, name? }`.
pub fn flow_subject(args: &serde_json::Value) -> Option<Subject> {
    // One that is not saved yet has no id of its own; it is asked about as a new one.
    if args["new"].as_bool() == Some(true) {
        return Some(Subject::new("new-automation", "a new automation"));
    }
    let id = args["id"].as_str().unwrap_or_default().trim();
    if id.is_empty() {
        return None;
    }
    let name = args["name"].as_str().unwrap_or_default().trim();
    let title = if name.is_empty() {
        "this automation".to_owned()
    } else {
        name.chars().take(LONGEST_TITLE).collect()
    };
    Some(Subject::new(format!("automation:{id}"), title))
}

/// A chat a page draws itself, which Ask uses in place of the window.
#[derive(Debug, Clone, Copy)]
pub enum Own {
    /// Always there: Ask puts the keyboard in it.
    Always,
    /// Beside the page while this is set.
    Beside(RwSignal<bool>),
}

/// What the page on show has said of itself.
#[derive(Debug, Clone)]
struct Said {
    by: u32,
    about: Option<Subject>,
    own: Option<Own>,
    stay: bool,
}

/// Whether page `by` may speak, after page `last` did. Going from one page to the next, the new
/// one may speak before the old one is cleaned up; the old one must then leave it be.
fn may_speak(last: Option<u32>, by: u32) -> bool {
    last.is_none_or(|last| last <= by)
}

/// The chat window, and what the page on show is about. Kept by the shell.
#[derive(Debug, Clone, Copy)]
pub struct Asking {
    open: RwSignal<bool>,
    said: RwSignal<Option<Said>>,
    pages: StoredValue<u32>,
}

impl Asking {
    pub fn new() -> Self {
        Self {
            open: RwSignal::new(false),
            said: RwSignal::new(None),
            pages: StoredValue::new(0),
        }
    }

    /// For a page to say what it is about, until it goes.
    pub fn page(self) -> AskPage {
        self.pages.update_value(|pages| *pages += 1);
        let page = AskPage {
            asking: self,
            by: self.pages.get_value(),
        };
        on_cleanup(move || {
            let mine = self
                .said
                .try_with_untracked(|said| said.as_ref().is_some_and(|said| said.by == page.by));
            if mine == Some(true) {
                self.said.set(None);
            }
        });
        page
    }

    /// Whether the chat is open, and so to be opened by a page that draws its own.
    pub fn is_open(self) -> bool {
        self.open.get_untracked()
    }

    pub fn close(self) {
        self.open.set(false);
        focus(".sidebar .ask-entry");
    }

    fn own(self) -> Option<Own> {
        self.said
            .with(|said| said.as_ref().and_then(|said| said.own))
    }

    fn press(self) {
        match untrack(move || self.own()) {
            Some(Own::Always) => focus_chat(),
            Some(Own::Beside(beside)) => {
                let open = !beside.get_untracked();
                beside.set(open);
                if open {
                    self.open.set(true);
                    focus_chat();
                } else {
                    self.close();
                }
            }
            None if self.is_open() => self.close(),
            None => self.open.set(true),
        }
    }
}

/// One page's say in what Ask is about.
#[derive(Debug, Clone, Copy)]
pub struct AskPage {
    asking: Asking,
    by: u32,
}

impl AskPage {
    /// What is on show, or `None` for nothing of its own.
    pub fn about(self, about: Option<Subject>) {
        let same = self.says(about.as_ref());
        if !same {
            self.say(|said| said.about = about);
        }
    }

    /// The chat the page draws itself, while it does.
    pub fn own(self, own: Option<Own>) {
        self.say(|said| said.own = own);
    }

    /// Whether leaving now would lose what is being done, so that Ask doesn't lead to Settings.
    pub fn stay(self, stay: bool) {
        self.say(|said| said.stay = stay);
    }

    /// Presses Ask about `about`. With the chat open about something else, it only turns to it.
    pub fn press_about(self, about: Option<Subject>) {
        let same = self.says(about.as_ref());
        self.about(about);
        if same || !self.asking.is_open() {
            press();
        }
    }

    fn says(self, about: Option<&Subject>) -> bool {
        self.asking.said.with_untracked(|said| {
            said.as_ref()
                .is_some_and(|said| said.by == self.by && said.about.as_ref() == about)
        })
    }

    fn say(self, change: impl FnOnce(&mut Said)) {
        let last = self
            .asking
            .said
            .with_untracked(|said| said.as_ref().map(|said| said.by));
        if !may_speak(last, self.by) {
            return;
        }
        self.asking.said.update(|said| {
            let mut now = said
                .take()
                .filter(|said| said.by == self.by)
                .unwrap_or(Said {
                    by: self.by,
                    about: None,
                    own: None,
                    stay: false,
                });
            change(&mut now);
            *said = Some(now);
        });
    }
}

/// What Ask does when it is pressed.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Offer {
    Chat,
    /// No model is ready: it leads to Settings, to set one up.
    SetUp,
    /// The same, while leaving the page would lose what is being done on it.
    NotNow,
}

/// What Ask offers. Where no model is ready it is only for an owner: anybody else would be sent
/// to a page they can't use.
fn offer(ready: bool, owner: bool, stay: bool) -> Option<Offer> {
    match (ready, owner, stay) {
        (true, ..) => Some(Offer::Chat),
        (false, true, false) => Some(Offer::SetUp),
        (false, true, true) => Some(Offer::NotNow),
        (false, false, _) => None,
    }
}

/// What the page on show is asked about.
fn on_show() -> Memo<Subject> {
    let asking = expect_context::<Asking>();
    let Session(session) = expect_context::<Session>();
    Memo::new(move |_| {
        let owner = session.with(|s| s.as_ref().is_none_or(|s| s.owner));
        asking
            .said
            .with(|said| subject(said.as_ref().and_then(|said| said.about.as_ref()), owner))
    })
}

/// The button, in the sidebar, and its keys: Ctrl+K, or ⌘K on a Mac.
#[component]
pub fn AskEntry() -> impl IntoView {
    let asking = expect_context::<Asking>();
    let Assistant(assistant) = expect_context::<Assistant>();
    let Session(session) = expect_context::<Session>();
    let about = on_show();
    let offered = Memo::new(move |_| {
        offer(
            assistant.with(|status| status.as_ref().is_some_and(|status| status.ready)),
            session.with(|s| s.as_ref().is_none_or(|s| s.owner)),
            asking
                .said
                .with(|said| said.as_ref().is_some_and(|said| said.stay)),
        )
    });
    let open = move || match asking.own() {
        Some(Own::Always) => true,
        Some(Own::Beside(beside)) => beside.get(),
        None => asking.open.get(),
    };
    let listening = window_event_listener(ev::keydown, |event| {
        if !event.default_prevented() && keys::asks(&event) && press() {
            event.prevent_default();
        }
    });
    on_cleanup(move || listening.remove());

    let inside = || {
        view! {
            <Spark />
            <span class="label">"Ask"</span>
        }
    };
    move || {
        offered.get().map(|offer| match offer {
            Offer::Chat => view! {
                <button
                    type="button"
                    class="ask-entry"
                    class:on=open
                    aria-label=move || about.get().heading()
                    aria-expanded=move || open().to_string()
                    aria-keyshortcuts=keys::ARIA
                    title=move || format!("{} ({})", about.get().heading(), keys::hint())
                    on:click=move |_| asking.press()
                >
                    {inside()}
                    <kbd class="label" aria-hidden="true">{keys::hint()}</kbd>
                </button>
            }
            .into_any(),
            // A link and not a button, so a page with unsaved changes is asked about first, as
            // with any link that leads away from it (app_frame.rs).
            Offer::SetUp => view! {
                <a
                    href="/settings#assistant"
                    class="ask-entry quiet"
                    title="Ask: set up the assistant in Settings"
                >
                    {inside()}
                </a>
            }
            .into_any(),
            Offer::NotNow => view! {
                <button
                    type="button"
                    class="ask-entry quiet"
                    disabled=true
                    title="The assistant is not set up. Save or cancel your changes, then set it up in Settings."
                >
                    {inside()}
                </button>
            }
            .into_any(),
        })
    }
}

/// Presses Ask, as its keys do. False where there is no Ask to press: a kiosk, or a home asking
/// who is there.
pub fn press() -> bool {
    let Some(entry) = find(".sidebar .ask-entry").filter(drawn) else {
        return false;
    };
    // A window over the page has the keyboard to itself. One with a chat of its own, the helper
    // builder, is asked in that.
    if find(".modal-backdrop, .feed-backdrop, .welcome, .camera-stage.is-full").is_some() {
        focus(".modal .composer textarea");
    } else {
        entry.click();
    }
    true
}

fn find(selector: &str) -> Option<web_sys::HtmlElement> {
    document()
        .query_selector(selector)
        .ok()
        .flatten()
        .and_then(|found| found.dyn_into().ok())
}

fn drawn(element: &web_sys::HtmlElement) -> bool {
    element.get_bounding_client_rect().width() > 0.0
}

fn focus(selector: &str) {
    if let Some(found) = find(selector) {
        let _ = found.focus();
    }
}

/// Puts the keyboard in the chat once it is drawn. Not on a phone, where the keys on the screen
/// would come up over what was said.
fn focus_chat() {
    if !crate::phone::is_narrow() {
        set_timeout(
            || focus(".ask-pop .composer textarea, main .composer textarea"),
            std::time::Duration::ZERO,
        );
    }
}

/// The chat window Ask opens. It sits in the shell, over the page, and stays as the page
/// changes: what it is about changes with it, and its heading says so.
#[component]
pub fn Popover() -> impl IntoView {
    let asking = expect_context::<Asking>();
    let about = on_show();
    let scope = Memo::new(move |_| about.get().scope);
    let title = Signal::derive(move || about.get().title);
    // A page with a chat of its own has that one alone.
    let shown = Memo::new(move |_| asking.open.get() && asking.own().is_none());
    Effect::new(move |_| {
        if shown.get() {
            focus_chat();
        }
    });
    let close = Callback::new(move |()| asking.close());
    move || {
        shown.get().then(|| {
            view! {
                <div
                    class="ask-pop"
                    role="dialog"
                    aria-label=move || about.get().heading()
                    on:keydown=move |event: ev::KeyboardEvent| {
                        if event.key() == "Escape" {
                            asking.close();
                        }
                    }
                >
                    {move || view! { <Chat scope=scope.get() title=title on_close=close /> }}
                </div>
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lamp() -> Subject {
        Subject::new("device:hall_light", "Hall light")
    }

    #[test]
    fn a_chat_says_what_it_is_about() {
        assert_eq!(lamp().heading(), "Ask about Hall light");
        assert_eq!(Subject::home().heading(), "Ask about your home");
    }

    #[test]
    fn a_page_with_nothing_of_its_own_is_about_the_whole_home() {
        assert_eq!(subject(None, true), Subject::home());
        assert_eq!(subject(Some(&lamp()), true), lamp());
        assert_eq!(subject(Some(&lamp()), false), lamp());
    }

    #[test]
    fn a_chat_only_an_owner_may_have_is_the_whole_homes_for_anybody_else() {
        for scope in ["settings", "helpers", "new-dashboard", "dashboard:hall"] {
            let own = Subject::new(scope, "it");
            assert_eq!(subject(Some(&own), true), own, "{scope}");
            assert_eq!(subject(Some(&own), false), Subject::home(), "{scope}");
        }
        for scope in ["automation:dusk", "new-automation", "floorplan:ground"] {
            let own = Subject::new(scope, "it");
            assert_eq!(subject(Some(&own), false), own, "{scope}");
        }
    }

    #[test]
    fn the_page_that_has_gone_does_not_speak_over_the_one_on_show() {
        // The new page speaks before the old one is cleaned up, and the old one once more.
        assert!(may_speak(None, 1));
        assert!(may_speak(Some(1), 1));
        assert!(may_speak(Some(1), 2));
        assert!(!may_speak(Some(2), 1));
    }

    #[test]
    fn ask_opens_settings_only_for_an_owner_and_never_drops_a_plan_being_drawn() {
        let way = |ready, owner, stay| offer(ready, owner, stay);
        assert_eq!(way(true, true, false), Some(Offer::Chat));
        assert_eq!(way(true, false, true), Some(Offer::Chat));
        assert_eq!(way(false, true, false), Some(Offer::SetUp));
        assert_eq!(way(false, true, true), Some(Offer::NotNow));
        assert_eq!(way(false, false, false), None);
    }

    #[test]
    fn the_keys_are_ctrl_k_and_on_a_mac_command_k() {
        // mac, then ctrl, meta, and alt or shift.
        let asks = |mac, key, held| keys::is_ask(mac, key, "KeyK", held);
        assert!(asks(false, "k", (true, false, false)));
        assert!(asks(false, "K", (true, false, false)), "with Caps Lock");
        assert!(asks(true, "k", (false, true, false)));
        // On a Mac Ctrl+K cuts to the end of the line in a text box.
        assert!(!asks(true, "k", (true, false, false)));
        assert!(!asks(false, "k", (false, true, false)));
        assert!(!asks(false, "k", (true, false, true)));
        assert!(!asks(false, "k", (false, false, false)));
        // The letter decides, and the key's place only where the letters aren't Latin.
        assert!(!asks(false, "t", (true, false, false)));
        assert!(asks(false, "\u{43b}", (true, false, false)));
    }

    #[test]
    fn an_automation_is_named_by_its_page() {
        let of = |args| flow_subject(&args);
        assert_eq!(
            of(serde_json::json!({ "id": "dusk", "name": " Lights at dusk " })),
            Some(Subject::new("automation:dusk", "Lights at dusk"))
        );
        // An older page says no name.
        assert_eq!(
            of(serde_json::json!({ "id": "dusk" })),
            Some(Subject::new("automation:dusk", "this automation"))
        );
        // One that isn't saved has an id nobody else knows.
        assert_eq!(
            of(serde_json::json!({ "id": "x", "new": true, "name": "New automation" })),
            Some(Subject::new("new-automation", "a new automation"))
        );
        assert_eq!(of(serde_json::json!({ "id": " " })), None);
        assert_eq!(of(serde_json::Value::Null), None);
        let long = of(serde_json::json!({ "id": "a", "name": "x".repeat(500) }));
        assert_eq!(long.map(|s| s.title.chars().count()), Some(LONGEST_TITLE));
    }
}
