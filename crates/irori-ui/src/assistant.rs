//! The assistant: a Settings card, a quiet Ask button, and one chat per view.
//!
//! Ask is a real button before a model is ready. It opens Settings at this card. Once a model
//! is ready it opens a chat window under itself, about the thing the page is showing, and the
//! sidebar grows an entry for the chat about the whole home.

use std::collections::HashMap;

use leptos::ev;
use leptos::prelude::*;

use crate::terminal::TerminalButton;
use leptos::task::spawn_local;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_location, use_navigate};
use web_sys::wasm_bindgen::JsCast as _;

use crate::Assistant;
use crate::api::{self, AssistantStatus, Progress, Streamed};

/// One conversation as the page holds it: what was said, what is being typed, and the answer
/// on its way.
#[derive(Debug, Clone, Copy)]
struct Thread {
    messages: RwSignal<Vec<api::AssistantMessage>>,
    draft: RwSignal<String>,
    asking: RwSignal<bool>,
    phase: RwSignal<Phase>,
    /// The answer so far, while it is being written.
    writing: RwSignal<String>,
    trouble: RwSignal<Option<String>>,
    /// The question a failed answer was for, so it can be asked again without typing it.
    unanswered: RwSignal<Option<String>>,
    /// Seconds since the question was sent.
    waited: RwSignal<u32>,
    /// Which wait the clock is counting: a new question starts a new one.
    round: RwSignal<u32>,
    /// How much of the model's context the last answer took.
    used: RwSignal<Option<api::AssistantContext>>,
    /// The Floorplan page's working copy, while that page is open.
    desk: StoredValue<Option<Desk>>,
    /// The helper builder, while it is open: it takes what the model filled in.
    builder: StoredValue<Option<Callback<serde_json::Value>>>,
    /// The last helper handed to the builder (`BuilderDesk`).
    filled: StoredValue<Option<serde_json::Value>>,
    /// The Automations page, while it is open: it takes a flow the model suggested.
    flow_page: StoredValue<Option<Callback<serde_json::Value>>>,
    /// Whether this is the chat about an automation that is not saved yet, so the page can
    /// tell its suggestion from another flow's.
    for_new_flow: bool,
    /// The Dashboards pages, while one is open: they open a draft the model wrote.
    dashboard_page: StoredValue<Option<Callback<serde_json::Value>>>,
    /// The dashboard as the model is writing it, while it is (`Streamed::Building`).
    building: RwSignal<Option<serde_json::Value>>,
    /// The picture or PDF that will go with the next question.
    attached: RwSignal<Option<api::Attachment>>,
    /// Floors and rooms the assistant asked to have removed, waiting on a yes or a no.
    asked: RwSignal<Vec<api::Removal>>,
    /// The ones already answered, for this question: an answer read again from its start
    /// asks again, and somebody who said "keep it" has said it.
    answered: StoredValue<Vec<api::Removal>>,
}

/// The plan being edited on the Floorplan page, as the assistant reaches it: `read` is the
/// working copy while somebody is editing (and nothing otherwise), and `take` hands the page a
/// plan the model drew, to keep as one step it can undo.
///
/// The page lays this down while it is open and lifts it when it goes, so a conversation never
/// holds on to an editor that is no longer there.
#[derive(Debug, Clone, Copy)]
pub struct Desk {
    pub read: Callback<(), Option<irori_types::Floorplan>>,
    /// The conversation it was drawn in, and the plan: the page takes it only for the floor it
    /// is showing.
    pub take: Callback<(String, irori_types::Floorplan)>,
}

/// Every conversation this page has opened, by what it is about. Kept by the shell and not by
/// the chat drawn on a page, so a question asked on one page is still there, and still being
/// answered, after a look at another.
#[derive(Debug, Clone)]
pub struct Chats {
    /// The shell's own owner. A conversation's signals belong to it, so they outlive the page
    /// that first opened the conversation.
    owner: Owner,
    threads: StoredValue<HashMap<String, Thread>>,
    desk: StoredValue<Option<Desk>>,
    builder: StoredValue<Option<Callback<serde_json::Value>>>,
    filled: StoredValue<Option<serde_json::Value>>,
    flow_page: StoredValue<Option<Callback<serde_json::Value>>>,
    dashboard_page: StoredValue<Option<Callback<serde_json::Value>>>,
    /// What the chats on this browser are set to answer with.
    pick: RwSignal<Pick>,
}

/// Where the helper builder takes what the model filled in, while it is open.
#[derive(Debug, Clone, Copy)]
pub struct BuilderDesk {
    builder: StoredValue<Option<Callback<serde_json::Value>>>,
    /// The last helper handed over. An answer read again from its start says it again, and
    /// must not undo what the person changed since; a builder opened afresh takes it again.
    filled: StoredValue<Option<serde_json::Value>>,
}

impl BuilderDesk {
    /// The builder saying it has opened, or — with `None` — that it has closed.
    pub fn lay(self, builder: Option<Callback<serde_json::Value>>) {
        self.filled.set_value(None);
        self.builder.set_value(builder);
    }
}

/// A dashboard's chat, as its page sees it.
#[derive(Debug, Clone, Copy)]
pub struct BoardChat {
    messages: RwSignal<Vec<api::AssistantMessage>>,
    asking: RwSignal<bool>,
    pub building: RwSignal<Option<serde_json::Value>>,
}

impl BoardChat {
    /// Whether anything has been asked in it, or is being.
    pub fn started(&self) -> bool {
        self.asking.get() || self.messages.with(|turns| !turns.is_empty())
    }

    /// Whether an answer is being written in it now.
    pub fn answering(&self) -> bool {
        self.asking.get()
    }
}

/// Where the Automations page takes a flow the model suggested, while that page is open.
#[derive(Debug, Clone, Copy)]
pub struct FlowDesk {
    send: StoredValue<Option<Callback<serde_json::Value>>>,
}

impl FlowDesk {
    /// The page saying it can take a suggestion, or — with `None` — that it has gone.
    pub fn lay(self, send: Option<Callback<serde_json::Value>>) {
        self.send.set_value(send);
    }
}

/// The connection chosen in a chat, and the effort chosen for each connection. Kept in the
/// browser, so it is each person's own and every chat on the page agrees.
#[derive(Debug, Clone, Default, PartialEq)]
struct Pick {
    connection: String,
    efforts: HashMap<String, String>,
}

const PICK_KEY: &str = "irori.assistant.";

impl Pick {
    fn read() -> Self {
        let Ok(Some(storage)) = window().local_storage() else {
            return Self::default();
        };
        let get = |name: &str| {
            storage
                .get_item(&format!("{PICK_KEY}{name}"))
                .ok()
                .flatten()
                .unwrap_or_default()
        };
        Self {
            connection: get("connection"),
            efforts: ["local", "cloud", "subscription"]
                .into_iter()
                .map(|id| (id.to_owned(), get(&format!("effort.{id}"))))
                .collect(),
        }
    }

    fn write(&self) {
        let Ok(Some(storage)) = window().local_storage() else {
            return;
        };
        let _ = storage.set_item(&format!("{PICK_KEY}connection"), &self.connection);
        for (id, effort) in &self.efforts {
            let _ = storage.set_item(&format!("{PICK_KEY}effort.{id}"), effort);
        }
    }

    /// The connection a question goes to: the one chosen while it is set up, ready or not,
    /// and otherwise the default. A connection that is not ready is never swapped for one
    /// that is: the question could then leave the house when it was meant to stay here.
    fn connection<'a>(&self, status: &'a AssistantStatus) -> Option<&'a api::Connection> {
        let set_up = |id: &str| status.connections.iter().find(|one| one.id == id);
        set_up(&self.connection).or_else(|| set_up(&status.mode))
    }

    /// The effort chosen for `connection`, while its model still has it.
    fn effort(&self, connection: &api::Connection) -> Option<String> {
        self.efforts
            .get(&connection.id)
            .filter(|effort| connection.efforts.contains(effort))
            .cloned()
    }
}

/// A connection's name, as the chat lists it.
fn connection_name(connection: &api::Connection) -> String {
    let name = match connection.id.as_str() {
        "local" => "On this machine",
        "cloud" => "Cloud model",
        _ => "Claude subscription",
    };
    if connection.model.is_empty() {
        name.to_owned()
    } else {
        format!("{name}: {}", connection.model)
    }
}

impl Chats {
    /// Call from the shell, whose lifetime the conversations take.
    pub fn new() -> Self {
        Self {
            owner: Owner::current().unwrap_or_default(),
            threads: StoredValue::new(HashMap::new()),
            desk: StoredValue::new(None),
            builder: StoredValue::new(None),
            filled: StoredValue::new(None),
            flow_page: StoredValue::new(None),
            dashboard_page: StoredValue::new(None),
            pick: RwSignal::new(Pick::read()),
        }
    }

    /// The Floorplan page saying where its working copy is, or — with `None` — that it has
    /// gone.
    pub fn lay(&self, desk: Option<Desk>) {
        self.desk.set_value(desk);
    }

    /// Where the helper builder lays itself down while it is open.
    pub fn builder_desk(&self) -> BuilderDesk {
        BuilderDesk {
            builder: self.builder,
            filled: self.filled,
        }
    }

    /// Where the Automations page lays itself down while it is open.
    pub fn flow_desk(&self) -> FlowDesk {
        FlowDesk {
            send: self.flow_page,
        }
    }

    /// Where the Dashboards pages lay themselves down while one is open.
    pub fn dashboard_desk(&self) -> FlowDesk {
        FlowDesk {
            send: self.dashboard_page,
        }
    }

    /// What a dashboard's page shows of its chat: whether anything has been asked in it yet,
    /// and the dashboard as the model is writing it.
    pub fn board_chat(&self, scope: &str) -> BoardChat {
        let thread = self.thread(scope);
        BoardChat {
            messages: thread.messages,
            asking: thread.asking,
            building: thread.building,
        }
    }

    fn thread(&self, scope: &str) -> Thread {
        if let Some(thread) = self
            .threads
            .with_value(|threads| threads.get(scope).copied())
        {
            return thread;
        }
        let thread = self.owner.with(|| Thread {
            messages: RwSignal::new(Vec::new()),
            draft: RwSignal::new(String::new()),
            asking: RwSignal::new(false),
            phase: RwSignal::new(Phase::Thinking),
            writing: RwSignal::new(String::new()),
            trouble: RwSignal::new(None),
            unanswered: RwSignal::new(None),
            waited: RwSignal::new(0),
            round: RwSignal::new(0),
            used: RwSignal::new(None),
            desk: self.desk,
            builder: self.builder,
            filled: self.filled,
            attached: RwSignal::new(None),
            asked: RwSignal::new(Vec::new()),
            answered: StoredValue::new(Vec::new()),
            flow_page: self.flow_page,
            for_new_flow: scope == "new-automation",
            dashboard_page: self.dashboard_page,
            building: RwSignal::new(None),
        });
        self.threads.update_value(|threads| {
            threads.insert(scope.to_owned(), thread);
        });
        thread
    }
}

impl Thread {
    /// Shows that an answer is on its way, and counts the seconds until it is here. A model
    /// on a small machine can take minutes; the count says it is still going.
    fn wait(self, already: u32) {
        self.writing.set(String::new());
        self.phase.set(Phase::Thinking);
        self.waited.set(already);
        self.asking.set(true);
        let round = self.round.get_untracked() + 1;
        self.round.set(round);
        spawn_local(async move {
            loop {
                gloo_timers::future::sleep(std::time::Duration::from_secs(1)).await;
                if !self.asking.get_untracked() || self.round.get_untracked() != round {
                    return;
                }
                self.waited.update(|seconds| *seconds += 1);
            }
        });
    }

    /// What each piece of an answer does to the page.
    fn hear(self, scope: &str) -> impl FnMut(Streamed) + use<> {
        let scope = scope.to_owned();
        move |event| match event {
            Streamed::Delta(delta) => {
                self.writing.update(|answer| answer.push_str(&delta));
                self.phase.set(Phase::Writing);
            }
            Streamed::Step(tool) => self.phase.set(Phase::Looking(tool)),
            // Only the Floorplan page can take a plan, and only while it is there to.
            Streamed::Plan(plan) => {
                if let Some(desk) = self.desk.get_value() {
                    desk.take.run((scope.clone(), *plan));
                }
            }
            // Each is asked once, however many times the answer is read from its start.
            Streamed::Confirm(removals) => self.asked.update(|asked| {
                for removal in removals {
                    let settled = self
                        .answered
                        .with_value(|answered| answered.contains(&removal));
                    if !settled && !asked.contains(&removal) {
                        asked.push(removal);
                    }
                }
            }),
            // Only the helper builder can take a helper, and each one only once.
            Streamed::Helper(helper) => {
                if self
                    .filled
                    .with_value(|filled| filled.as_ref() == Some(&helper))
                {
                    return;
                }
                if let Some(builder) = self.builder.get_value() {
                    self.filled.set_value(Some(helper.clone()));
                    builder.run(helper);
                }
            }
            // The Automations page, while it is the one on show.
            Streamed::Flow(flow) => {
                if let Some(send) = self.flow_page.get_value() {
                    send.run(serde_json::json!({ "new": self.for_new_flow, "flow": flow }));
                }
            }
            // A Dashboards page, which opens the draft.
            Streamed::Dashboard(draft) => {
                self.building.set(None);
                if let Some(send) = self.dashboard_page.get_value() {
                    send.run(draft);
                }
            }
            Streamed::Building(building) => self.building.set(Some(building)),
            Streamed::Failed(_) | Streamed::Done => {}
        }
    }

    /// The answer to `question` has ended, well or badly. What Irori kept is what is shown:
    /// a reply that failed or was stopped isn't kept, and neither is its question.
    async fn settle(self, scope: &str, question: String, result: Result<(), String>) {
        let kept = api::assistant_transcript(scope).await;
        // Only what Irori says it kept is shown as kept: an answer that ended may have been
        // stopped, and the words written so far are then nobody's reply.
        match kept {
            Ok(kept) => {
                self.messages.set(kept.turns);
                self.used.set(kept.context);
            }
            Err(error) if result.is_ok() => self.trouble.set(Some(error)),
            Err(_) => {}
        }
        if let Err(error) = result {
            self.trouble.set(Some(error));
            self.unanswered.set(Some(question));
        }
        self.writing.set(String::new());
        self.building.set(None);
        self.asking.set(false);
    }

    /// Reads the conversation as Irori has it. A question Irori is still answering, asked
    /// before this page was loaded or from somewhere else, is joined where it has got to.
    fn load(self, scope: String) {
        // An answer this page is already reading is ahead of anything it could fetch.
        if self.asking.get_untracked() {
            return;
        }
        spawn_local(async move {
            let kept = match api::assistant_transcript(&scope).await {
                Ok(kept) => kept,
                Err(error) => {
                    self.trouble.set(Some(error));
                    return;
                }
            };
            if self.asking.get_untracked() {
                return;
            }
            // Coming back to a conversation nothing was added to draws nothing again.
            if self.messages.with_untracked(|turns| *turns != kept.turns) {
                self.messages.set(kept.turns);
            }
            if self.used.get_untracked() != kept.context {
                self.used.set(kept.context);
            }
            let Some(pending) = kept.pending else {
                return;
            };
            if let Some(why) = pending.failed {
                self.trouble.set(Some(why));
                self.unanswered.set(Some(pending.question));
                return;
            }
            self.trouble.set(None);
            self.unanswered.set(None);
            self.messages.update(|turns| {
                turns.push(api::AssistantMessage {
                    role: "user".to_owned(),
                    body: pending.question.clone(),
                })
            });
            self.wait(pending.seconds);
            let result = api::assistant_follow(&scope, self.hear(&scope)).await;
            self.settle(&scope, pending.question, result).await;
        });
    }

    /// Asks what is in the box.
    fn ask(self, scope: String, choice: (Option<String>, Option<String>)) {
        if self.asking.get_untracked() {
            return;
        }
        let attachment = self.attached.get_untracked();
        let text = self.draft.get_untracked().trim().to_owned();
        // A picture with nothing said about it is a request to draw it.
        let text = match (&attachment, text.is_empty()) {
            (Some(_), true) => "Draw this floorplan.".to_owned(),
            (None, true) => return,
            _ => text,
        };
        self.draft.set(String::new());
        self.attached.set(None);
        // A new question starts with nothing asked and nothing answered.
        self.asked.set(Vec::new());
        self.answered.set_value(Vec::new());
        self.trouble.set(None);
        self.unanswered.set(None);
        self.wait(0);
        self.messages.update(|turns| {
            turns.push(api::AssistantMessage {
                role: "user".to_owned(),
                body: text.clone(),
            })
        });
        // The plan being edited goes with a question asked on the Floorplan page, so the model
        // sees — and may draw on — what is on the screen and not what was last saved.
        let plan = scope
            .starts_with("floorplan:")
            .then(|| self.desk.get_value())
            .flatten()
            .and_then(|desk| desk.read.run(()));
        spawn_local(async move {
            let result = api::assistant_ask(
                &scope,
                &text,
                plan.as_ref(),
                attachment.as_ref(),
                choice,
                self.hear(&scope),
            )
            .await;
            self.settle(&scope, text, result).await;
        });
    }

    /// Stops the answer on its way. Its question goes back in the box, to change or send again.
    fn stop(self, scope: String) {
        let asked = self.messages.with_untracked(|turns| {
            turns
                .last()
                .filter(|turn| turn.role == "user")
                .map(|turn| turn.body.clone())
        });
        // How much had been said before this question.
        let before = self.messages.with_untracked(Vec::len).saturating_sub(1);
        spawn_local(async move {
            match api::assistant_stop(&scope).await {
                Ok(()) => {
                    // An answer that finished just as it was stopped was kept after all, and
                    // its question then isn't one to send again.
                    let kept = api::assistant_transcript(&scope).await;
                    if let Some(asked) = asked
                        && kept.is_ok_and(|kept| kept.turns.len() <= before)
                        && self.draft.with_untracked(String::is_empty)
                    {
                        self.draft.set(asked);
                    }
                }
                Err(error) => self.trouble.set(Some(error)),
            }
        });
    }
}

/// The chat window an Ask button opened: what it is about, and where the button was.
#[derive(Debug, Clone, PartialEq)]
pub struct AskAt {
    /// `device:<id>` or `automation:<id>`.
    pub scope: String,
    pub title: String,
    /// From the top of the window to the top of the chat.
    top: f64,
    /// From the right of the window to the right of the chat.
    right: f64,
}

/// Whether the local model's log window is open. Kept by the shell, so a chat and the
/// Settings card open the same one and it is drawn over both.
#[derive(Debug, Clone, Copy)]
pub struct ModelLog(pub RwSignal<bool>);

/// Which chat window is open, if one is. One at a time, shared by every Ask on the page.
#[derive(Debug, Clone, Copy)]
pub struct Asking(pub RwSignal<Option<AskAt>>);

/// A paperclip: a file to go with the question.
const CLIP: &str = r#"<path d="M20 11.5l-8 8a5 5 0 0 1-7-7l8.5-8.5a3.3 3.3 0 0 1 4.7 4.7L9.8 17a1.7 1.7 0 0 1-2.4-2.4L15 7" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#;

/// The most a file to attach may be: what Irori will take (`Attachment::MOST` on the server).
const MOST_ATTACHED: f64 = 8.0 * 1024.0 * 1024.0;

/// Reads a chosen file into what goes with a question, or says why it can't go.
async fn read_file(file: web_sys::File) -> Result<api::Attachment, String> {
    let media_type = file.type_();
    let known = matches!(
        media_type.as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "application/pdf"
    );
    if !known {
        return Err("Unsupported file type. Use a PNG, JPEG, WebP, GIF or PDF file.".into());
    }
    if file.size() > MOST_ATTACHED {
        return Err("The file is too large. The maximum size is 8 MB.".into());
    }
    let buffer = wasm_bindgen_futures::JsFuture::from(file.array_buffer())
        .await
        .map_err(|_| "The file could not be read.".to_owned())?;
    let bytes = web_sys::js_sys::Uint8Array::new(&buffer).to_vec();
    Ok(api::Attachment {
        name: file.name(),
        media_type,
        data: api::base64(&bytes),
    })
}

/// How wide the chat window is drawn, in pixels: `.ask-pop`'s 26rem.
const POP_WIDTH: f64 = 416.0;

/// What an Ask button does: Settings while no model is ready, and otherwise a chat window
/// under the button, whose bottom edge is `bottom` and right edge `right`. Asking the same
/// thing again closes it.
pub fn ask(
    assistant: Assistant,
    asking: Asking,
    navigate: &impl Fn(&str, NavigateOptions),
    scope: Option<String>,
    title: String,
    bottom: f64,
    right: f64,
) {
    let ready = assistant
        .0
        .get_untracked()
        .is_some_and(|status| status.ready);
    let Some(scope) = scope.filter(|_| ready) else {
        navigate("/settings#assistant", Default::default());
        return;
    };
    if asking
        .0
        .with_untracked(|at| at.as_ref().is_some_and(|at| at.scope == scope))
    {
        asking.0.set(None);
        return;
    }
    let side = |read: Result<web_sys::wasm_bindgen::JsValue, _>, fallback: f64| {
        read.ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(fallback)
    };
    let width = side(window().inner_width(), 1024.0);
    let height = side(window().inner_height(), 768.0);
    asking.0.set(Some(AskAt {
        scope,
        title,
        // Under the button, but never so low that the chat has no room to be a chat.
        top: (bottom + 8.0).min(height - 360.0).max(8.0),
        // Its right edge under the button's, unless the button is so far left that the chat
        // would hang off that side of the window: then as far left as it fits.
        right: (width - right)
            .min(width - POP_WIDTH.min(width - 24.0) - 12.0)
            .max(12.0),
    }));
}

/// Opens the chat about `scope` under itself when a model is ready, and Settings otherwise.
///
/// Where no model is ready it is only for an owner, who is led to set one up: anybody else
/// would be sent to a page they can't use. A person with only some rooms is answered from
/// those rooms (`docs/specs/access.md` §2).
#[component]
pub fn Ask(
    scope: String,
    title: String,
    /// The button's words, where "Ask" alone would not say what it starts.
    #[prop(optional, into)]
    label: Option<String>,
) -> impl IntoView {
    let crate::Session(session) = expect_context::<crate::Session>();
    let assistant = expect_context::<Assistant>();
    let owner = move || session.with(|s| s.as_ref().is_none_or(|s| s.owner));
    let ready = move || assistant.0.get().is_some_and(|status| status.ready);
    move || {
        (ready() || owner()).then(|| {
            view! { <AskButton scope=scope.clone() title=title.clone() label=label.clone() /> }
        })
    }
}

#[component]
fn AskButton(scope: String, title: String, label: Option<String>) -> impl IntoView {
    let label = label.unwrap_or_else(|| "Ask".to_owned());
    let hint = label.clone();
    let assistant = expect_context::<Assistant>();
    let asking = expect_context::<Asking>();
    let navigate = use_navigate();
    let quiet = move || !assistant.0.get().is_some_and(|status| status.ready);
    let open = {
        let scope = scope.clone();
        move || {
            asking
                .0
                .with(|at| at.as_ref().is_some_and(|at| at.scope == scope))
        }
    };
    view! {
        <button
            type="button"
            class="ask"
            class:ask-quiet=quiet
            class:on=open.clone()
            aria-expanded=move || open().to_string()
            title=hint
            on:click=move |event: ev::MouseEvent| {
                let Some(button) = event
                    .current_target()
                    .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                else {
                    return;
                };
                let rect = button.get_bounding_client_rect();
                ask(
                    assistant,
                    asking,
                    &navigate,
                    Some(scope.clone()),
                    title.clone(),
                    rect.bottom(),
                    rect.right(),
                );
            }
        >
            <Spark />
            {label}
        </button>
    }
}

#[component]
pub fn Spark() -> impl IntoView {
    view! {
        <svg class="spark" viewBox="0 0 24 24" aria-hidden="true">
            <path d="M12 3l1.9 5.6L19.5 10l-5.6 1.9L12 17.5l-1.9-5.6L4.5 10l5.6-1.4z"
                fill="currentColor" />
        </svg>
    }
}

/// The chat window an Ask opened. It sits in the shell, over the page, so the same window
/// serves a button on a page and one inside an extension's frame.
#[component]
pub fn Popover() -> impl IntoView {
    let asking = expect_context::<Asking>();
    let location = use_location();
    // Going to another page leaves the thing the chat was about.
    Effect::new(move |before: Option<String>| {
        let path = location.pathname.get();
        if before.is_some_and(|before| before != path) {
            asking.0.set(None);
        }
        path
    });
    move || {
        asking.0.get().map(|at| {
            let close = Callback::new(move |_: ()| asking.0.set(None));
            let label = format!("Ask about {}", at.title);
            view! {
                <div
                    class="ask-pop"
                    role="dialog"
                    aria-label=label
                    style=format!("--top: {}px; --right: {}px", at.top, at.right)
                    on:keydown=move |event: ev::KeyboardEvent| {
                        if event.key() == "Escape" {
                            asking.0.set(None);
                        }
                    }
                >
                    <Chat scope=at.scope title=at.title on_close=close />
                </div>
            }
        })
    }
}

/// `/assistant`: the chat about the whole home.
#[component]
pub fn Page() -> impl IntoView {
    let assistant = expect_context::<Assistant>();
    let crate::Session(session) = expect_context::<crate::Session>();
    let owner = move || session.with(|s| s.as_ref().is_none_or(|s| s.owner));
    view! {
        <div class="page-head">
            <h1>"Assistant"</h1>
            {move || owner().then(|| view! {
                <div class="page-actions"><crate::dashboards::CreateDashboard /></div>
            })}
        </div>
        {move || {
            assistant.0.get().filter(|status| !status.ready).map(|status| view! {
                <p class="why">
                    {status.detail}
                    {owner().then(|| view! {
                        " "
                        <a href="/settings#assistant">"Set it up in Settings."</a>
                    })}
                </p>
            })
        }}
        <div class="chat-page">
            <Chat scope="general".to_owned() title="Your home".to_owned() />
        </div>
    }
}

/// What the model is doing between the question and the end of the answer.
#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Thinking,
    /// Running a tool. Its name.
    Looking(String),
    Writing,
}

impl Phase {
    fn words(&self) -> &'static str {
        match self {
            Self::Thinking => "Thinking",
            Self::Looking(tool) => match tool.as_str() {
                "queued" => "Waiting for the model to finish another answer",
                "thinking" => "Thinking",
                "list_devices" => "Reading the home",
                "get_device" => "Checking a device",
                "recent_states" => "Reading recent values",
                "read_logs" => "Reading the log",
                "read_settings" => "Reading Irori's settings",
                "list_automations" => "Reading the automations",
                "get_automation" => "Reading an automation",
                "read_floorplan" => "Reading the plan",
                "edit_floorplan" => "Drawing on the plan",
                "edit_home" => "Arranging floors and rooms",
                "list_entities" => "Reading the home's contents",
                "list_helpers" => "Reading the helpers",
                "helper_kinds" => "Reading the kinds of helper",
                "propose_helper" => "Filling in the helper",
                "read_flow" => "Reading the automation",
                "propose_flow" => "Suggesting a change",
                "read_dashboard" => "Reading the dashboard",
                "propose_dashboard" => "Writing",
                _ => "Searching",
            },
            Self::Writing => "Writing",
        }
    }
}

/// One conversation: what was said, the answer as it is written, and the box to ask in.
#[component]
pub fn Chat(
    scope: String,
    title: String,
    #[prop(optional)] on_close: Option<Callback<()>>,
    /// Questions to start from, offered while nothing has been asked: pressing one asks it.
    #[prop(default = None)]
    examples: Option<&'static [&'static str]>,
) -> impl IntoView {
    let chats = expect_context::<Chats>();
    let thread = chats.thread(&scope);
    let pick = chats.pick;
    let Thread {
        messages,
        draft,
        asking,
        phase,
        writing,
        trouble,
        unanswered,
        waited,
        used,
        attached,
        asked,
        answered,
        building: being_written,
        ..
    } = thread;
    let live = expect_context::<crate::Live>();
    // Removes what the person said yes to, as the person: the same request Settings makes,
    // held to the same rules about who may.
    let remove = move |removal: api::Removal| {
        spawn_local(async move {
            let done = match removal.kind.as_str() {
                "floor" => match removal.id.parse() {
                    Ok(id) => api::remove_floor(&id).await,
                    Err(_) => Err(format!("there is no floor `{}`", removal.id)),
                },
                _ => match removal.id.parse() {
                    Ok(id) => api::remove_area(&id).await,
                    Err(_) => Err(format!("there is no room `{}`", removal.id)),
                },
            };
            match done {
                Ok(()) => {
                    trouble.set(None);
                    crate::refresh(live);
                }
                Err(why) => trouble.set(Some(why)),
            }
            answered.update_value(|answered| answered.push(removal.clone()));
            asked.update(|asked| asked.retain(|waiting| *waiting != removal));
        });
    };
    let log = NodeRef::<leptos::html::Div>::new();
    let scope = StoredValue::new(scope);
    let assistant = expect_context::<Assistant>();
    let model_log = expect_context::<ModelLog>();
    // Ollama's own log, when the model is on this machine and Irori runs its Ollama.
    let chosen = Memo::new(move |_| {
        assistant
            .0
            .get()
            .and_then(|status| pick.with(|pick| pick.connection(&status).cloned()))
    });
    let has_log = move || {
        assistant.0.get().is_some_and(|status| status.managed)
            && chosen.get().is_some_and(|one| one.id == "local")
    };

    thread.load(scope.get_value());

    // The newest line stays in view, while reading back and while an answer grows.
    Effect::new(move |_| {
        messages.track();
        writing.track();
        asking.track();
        request_animation_frame(move || {
            if let Some(log) = log.try_get_untracked().flatten() {
                log.set_scroll_top(log.scroll_height());
            }
        });
    });

    let send = Callback::new(move |_: ()| {
        let choice = chosen.get_untracked().map_or((None, None), |one| {
            let effort = pick.with_untracked(|pick| pick.effort(&one));
            (Some(one.id), effort)
        });
        thread.ask(scope.get_value(), choice)
    });

    let clear = move |_| {
        let scope = scope.get_value();
        spawn_local(async move {
            match api::assistant_clear(&scope).await {
                Ok(()) => {
                    messages.set(Vec::new());
                    used.set(None);
                    trouble.set(None);
                    unanswered.set(None);
                }
                Err(error) => trouble.set(Some(error)),
            }
        });
    };

    let empty = move || messages.with(Vec::is_empty) && !asking.get();
    let about = title.clone();
    // The conversations that can change a copy the person has open: the plan, a helper, a flow.
    let on_plan = scope.with_value(|scope| scope.starts_with("floorplan:"));
    // The helper builder's conversation, which fills the form in beside it.
    let building = scope.with_value(|scope| scope == "helpers");
    let on_flow = scope.with_value(|scope| scope.starts_with("automation:"));
    let on_new_flow = scope.with_value(|scope| scope == "new-automation");
    let on_new_board = scope.with_value(|scope| scope == "new-dashboard");
    let on_board = scope.with_value(|scope| scope.starts_with("dashboard:"));
    let local = move || chosen.get().is_some_and(|one| one.id == "local");

    // Takes a file to go with the next question, however it arrived: chosen, or dropped.
    let attach = move |file: web_sys::File| {
        spawn_local(async move {
            match read_file(file).await {
                Ok(file) => {
                    trouble.set(None);
                    attached.set(Some(file));
                }
                Err(why) => trouble.set(Some(why)),
            }
        });
    };
    // How many of the chat's parts a dragged file is over. A drag leaves one part of the chat
    // as it enters the next, so "over the chat" is counted, not switched on and off.
    let over = RwSignal::new(0i32);
    let held = move || over.get() > 0;
    // A drag given up — let go of outside the window, or called off with Escape — never tells
    // the chat it left, and the count would stand. So a file dropped anywhere, or a drag that
    // leaves the window altogether, settles it.
    let dropped_anywhere = window_event_listener(ev::drop, move |_| over.set(0));
    let left_the_window = window_event_listener(ev::dragleave, move |event: ev::DragEvent| {
        if event.related_target().is_none() {
            over.set(0);
        }
    });
    on_cleanup(move || {
        dropped_anywhere.remove();
        left_the_window.remove();
    });
    // Only a file, and only where a file is taken: dragging a line of text across the chat
    // is not an offer of anything.
    let offered = move |event: &ev::DragEvent| {
        on_plan
            && event.data_transfer().is_some_and(|carried| {
                carried
                    .types()
                    .iter()
                    .any(|kind| kind.as_string().as_deref() == Some("Files"))
            })
    };

    view! {
        <section
            class="chat"
            class:dropping=held
            on:dragenter=move |event: ev::DragEvent| {
                if offered(&event) {
                    event.prevent_default();
                    over.update(|over| *over += 1);
                }
            }
            on:dragover=move |event: ev::DragEvent| {
                // Without this the browser doesn't let the drop happen here at all, and
                // opens the file in place of the page.
                if offered(&event) {
                    event.prevent_default();
                }
            }
            on:dragleave=move |event: ev::DragEvent| {
                if offered(&event) {
                    over.update(|over| *over = (*over - 1).max(0));
                }
            }
            on:drop=move |event: ev::DragEvent| {
                if !offered(&event) {
                    return;
                }
                event.prevent_default();
                over.set(0);
                let dropped = event
                    .data_transfer()
                    .and_then(|carried| carried.files())
                    .and_then(|files| files.get(0));
                if let Some(file) = dropped {
                    attach(file);
                }
            }
        >
            // What letting go here will do, said over the chat while a file is held over it.
            {move || held().then(|| view! {
                <div class="chat-drop" aria-hidden="true">
                    <svg viewBox="0 0 24 24" inner_html=CLIP></svg>
                    <span>"Drop a picture or PDF of a floorplan"</span>
                </div>
            })}
            <header class="chat-head">
                <Spark />
                <span class="chat-title">{title}</span>
                {move || used.get().map(|used| {
                    let (words, part) = context_words(used);
                    view! {
                        <span
                            class="chat-context"
                            class:high=part.is_some_and(|part| part >= 80.0)
                            title=context_title(used)
                        >
                            {part.map(|part| view! {
                                <span class="bar">
                                    <span style=format!("width: {part:.0}%")></span>
                                </span>
                            })}
                            {words}
                        </span>
                    }
                })}
                {move || has_log().then(|| view! {
                    <button
                        type="button"
                        class="chat-clear"
                        title="Log of the model on this machine"
                        on:click=move |_| model_log.0.set(true)
                    >
                        "Log"
                    </button>
                })}
                <button
                    type="button"
                    class="chat-clear"
                    disabled=move || empty() || asking.get()
                    on:click=clear
                >
                    "Clear"
                </button>
                {on_close.map(|close| view! {
                    <button
                        type="button"
                        class="chat-close"
                        aria-label="Close"
                        on:click=move |_| close.run(())
                    >
                        "×"
                    </button>
                })}
            </header>
            <div class="chat-log" node_ref=log>
                {move || empty().then(|| if on_plan {
                    view! {
                        <p class="chat-empty">
                            "Ask about " {about.clone()} ": its rooms, their contents and the \
                             automations that use them. "
                            "It can also draw walls, doors, windows and rooms, from a \
                             description or from an attached image or PDF of a plan. Each \
                             drawing is one step that can be undone. Nothing is saved until \
                             you select Save."
                        </p>
                    }.into_any()
                } else if building {
                    view! {
                        <p class="chat-empty">
                            "Describe the value to store or calculate, for example \u{201c}tell \
                             me when the lounge is too warm\u{201d} or \u{201c}hours the heating \
                             ran today\u{201d}. The form is filled in from the home's contents. \
                             Nothing is created until you select Create."
                        </p>
                    }.into_any()
                } else if on_new_board {
                    view! {
                        <p class="chat-empty">
                            "Describe the screen: what it is for, and what it shows and controls.                              For example \"a wall tablet by the front door with a clock, the door                              lock and the hall lights\". The draft opens here. Nothing is saved                              until you select Save."
                        </p>
                    }.into_any()
                } else if let Some(examples) = examples {
                    view! {
                        <div class="chat-start">
                            <p class="chat-empty">
                                "Describe the screen you want: what it is for, and what it shows \
                                 and controls. The assistant picks the devices, names the \
                                 dashboard and draws it here as you watch. Nothing is saved \
                                 until you select Save."
                            </p>
                            <ul class="chat-examples">
                                {examples.iter().map(|example| view! {
                                    <li>
                                        <button type="button" on:click=move |_| {
                                            draft.set((*example).to_owned());
                                            send.run(());
                                        }>
                                            <Spark />
                                            {*example}
                                        </button>
                                    </li>
                                }).collect_view()}
                            </ul>
                        </div>
                    }.into_any()
                } else if on_board {
                    view! {
                        <p class="chat-empty">
                            "Describe a change to this dashboard. The draft replaces it on \
                             screen. Nothing is saved until you select Save. Discard keeps the \
                             saved version."
                        </p>
                    }.into_any()
                } else if on_new_flow {
                    view! {
                        <p class="chat-empty">
                            "Describe what the automation does, for example \"turn the hall light \
                             on at sunset\". The result is drawn on the canvas with dashed \
                             lines. Nothing is saved until you select Save. Discard clears the \
                             canvas."
                        </p>
                    }.into_any()
                } else if on_flow {
                    view! {
                        <p class="chat-empty">
                            "Ask why it ran or did not run, or describe a change. Changes are \
                             drawn on the canvas with dashed lines. Nothing is saved until you \
                             select Save. Discard restores the previous version."
                        </p>
                    }.into_any()
                } else {
                    view! {
                        <p class="chat-empty">
                            "Ask about " {about.clone()} ". Answers use the current state of the \
                             home. Nothing is changed."
                        </p>
                    }.into_any()
                })}
                {move || {
                    messages
                        .get()
                        .into_iter()
                        .map(|message| {
                            if message.role == "user" {
                                view! { <div class="turn mine"><p>{message.body}</p></div> }
                                    .into_any()
                            } else {
                                view! {
                                    <div class="turn theirs rich">
                                        {crate::rich::render(&message.body)}
                                    </div>
                                }
                                .into_any()
                            }
                        })
                        .collect_view()
                }}
                {move || asking.get().then(|| view! {
                    <div class="turn theirs rich writing">
                        {move || crate::rich::render(&writing.get())}
                        <p class="chat-phase" aria-live="polite">
                            <span class="dots"><i></i><i></i><i></i></span>
                            {move || phase.get().words()}
                            // A dashboard on its way: which file, and how much of it.
                            {move || being_written.with(|building| {
                                if phase.get() == Phase::Thinking {
                                    return None;
                                }
                                let building = building.as_ref()?;
                                let bytes = building["bytes"].as_u64().unwrap_or(0);
                                let file = building["files"]
                                    .as_array()
                                    .and_then(|files| files.last())
                                    .and_then(|file| file[0].as_str())
                                    .map(|file| format!(" {file}"))
                                    .unwrap_or_default();
                                Some(format!("{file} · {} KB", bytes.div_ceil(1024)))
                            })}
                            {move || {
                                let seconds = waited.get();
                                (seconds >= 5).then(|| view! {
                                    <span class="chat-waited">{clock(seconds)}</span>
                                })
                            }}
                        </p>
                        {move || {
                            (waited.get() >= 20 && phase.get() == Phase::Thinking).then(|| {
                                if local() {
                                    view! {
                                        <p class="chat-slow">
                                            "A local model processes the whole question before \
                                             it answers. On a small machine this can take \
                                             several minutes."
                                        </p>
                                    }
                                    .into_any()
                                } else {
                                    view! {
                                        <p class="chat-slow">
                                            "The model is working out its answer. Some models \
                                             think for a few minutes before they write."
                                        </p>
                                    }
                                    .into_any()
                                }
                            })
                        }}
                    </div>
                })}
                {move || trouble.get().map(|why| view! {
                    <div class="chat-trouble">
                        <p>{why}</p>
                        <div class="chat-trouble-actions">
                            {move || unanswered.get().map(|question| view! {
                                <button type="button" class="quiet-button" on:click=move |_| {
                                    draft.set(question.clone());
                                    send.run(());
                                }>
                                    "Ask again"
                                </button>
                            })}
                            {move || has_log().then(|| view! {
                                <button type="button" class="quiet-button"
                                    on:click=move |_| model_log.0.set(true)>
                                    "See the model log"
                                </button>
                            })}
                        </div>
                    </div>
                })}
            </div>
            // What the assistant asked to have removed. It can't remove anything itself, so
            // each is put here as a question, and the answer is the person's.
            {move || asked.get().into_iter().map(|removal| {
                let (yes, no) = (removal.clone(), removal.clone());
                let what = if removal.kind == "floor" { "floor" } else { "room" };
                view! {
                    <div class="chat-confirm" role="alertdialog" aria-label="Remove?">
                        <p>
                            "Remove the " {what} " " <b>{removal.name.clone()}</b> "? "
                            <span class="muted">
                                {if removal.kind == "floor" {
                                    "Its rooms stay, on no floor. This is done at once, not on Save."
                                } else {
                                    "Its devices stay, in no room. This is done at once, not on Save."
                                }}
                            </span>
                        </p>
                        <span class="chat-confirm-actions token-sure">
                            <button type="button" class="press"
                                on:click=move |_| {
                                    let no = no.clone();
                                    answered.update_value(|answered| answered.push(no.clone()));
                                    asked.update(|asked| asked.retain(|waiting| *waiting != no));
                                }>
                                "Cancel"
                            </button>
                            <button type="button" class="danger-solid"
                                on:click=move |event| if crate::modal::on_its_own(&event) { remove(yes.clone()) }>
                                "Remove"
                            </button>
                        </span>
                    </div>
                }
            }).collect_view()}
            // The file that will go with the next question, and the way to take it back.
            {move || attached.get().map(|file| view! {
                <p class="attached">
                    <svg viewBox="0 0 24 24" aria-hidden="true" inner_html=CLIP></svg>
                    <span class="attached-name">{file.name}</span>
                    <button
                        type="button"
                        aria-label="Remove this file"
                        title="Remove this file"
                        on:click=move |_| attached.set(None)
                    >
                        "×"
                    </button>
                </p>
            })}
            // Which connection answers and how hard it thinks, where there is a choice.
            {move || {
                let status = assistant.0.get()?;
                let chosen = chosen.get()?;
                let all = status.connections.clone();
                let effort = pick.with(|pick| pick.effort(&chosen)).unwrap_or_default();
                let id = chosen.id.clone();
                (all.len() > 1 || !chosen.efforts.is_empty()).then(|| view! {
                    <div class="chat-picks">
                        {(all.len() > 1).then(|| view! {
                            <select aria-label="Connection"
                                title=if chosen.cloud {
                                    "Your question and data about the home go out of the house."
                                } else {
                                    "The answer comes from a model on this machine."
                                }
                                on:change=move |event| pick.update(|pick| {
                                    pick.connection = event_target_value(&event);
                                    pick.write();
                                })>
                                {all.iter().map(|one| view! {
                                    <option value=one.id.clone() selected=one.id == chosen.id>
                                        {if one.ready {
                                            connection_name(one)
                                        } else {
                                            format!("{} (not ready)", connection_name(one))
                                        }}
                                    </option>
                                }).collect_view()}
                            </select>
                        })}
                        {(!chosen.efforts.is_empty()).then(|| view! {
                            <select aria-label="Effort"
                                title="How hard the model thinks. More effort gives slower answers."
                                on:change=move |event| pick.update(|pick| {
                                    pick.efforts.insert(id.clone(), event_target_value(&event));
                                    pick.write();
                                })>
                                <option value="" selected=effort.is_empty()>"Effort: default"</option>
                                {chosen.efforts.iter().map(|level| view! {
                                    <option value=level.clone() selected=*level == effort>
                                        {format!("Effort: {level}")}
                                    </option>
                                }).collect_view()}
                            </select>
                        })}
                    </div>
                })
            }}
            <form
                class="composer"
                on:submit=move |event: ev::SubmitEvent| {
                    event.prevent_default();
                    send.run(());
                }
            >
                // Only where there is something to draw from a picture: the Floorplan's chat.
                {on_plan.then(|| view! {
                    <label class="attach" title="Attach a picture or PDF of a floorplan">
                        <span class="visually-hidden">"Attach a picture or PDF of a floorplan"</span>
                        <svg viewBox="0 0 24 24" aria-hidden="true" inner_html=CLIP></svg>
                        <input
                            type="file"
                            accept="image/png,image/jpeg,image/webp,image/gif,application/pdf"
                            on:change=move |event| {
                                let input = event_target::<web_sys::HtmlInputElement>(&event);
                                let file = input.files().and_then(|files| files.get(0));
                                // The same file can be chosen again after it's taken back.
                                input.set_value("");
                                if let Some(file) = file {
                                    attach(file);
                                }
                            }
                        />
                    </label>
                })}
                <textarea
                    rows="1"
                    aria-label="Message"
                    placeholder="Ask a question"
                    prop:value=move || draft.get()
                    on:input=move |event| draft.set(event_target_value(&event))
                    on:keydown=move |event: ev::KeyboardEvent| {
                        // Enter sends; Shift+Enter is a new line. Not while a word is still
                        // being composed, where Enter belongs to the keyboard.
                        if event.key() == "Enter" && !event.shift_key() && !event.is_composing() {
                            event.prevent_default();
                            send.run(());
                        }
                    }
                ></textarea>
                // Irori answers whether or not this chat is open, so while it does, the button
                // is the way to call the answer off.
                {move || if asking.get() {
                    view! {
                        <button
                            type="button"
                            class="send stop"
                            aria-label="Stop"
                            title="Stop answering"
                            on:click=move |_| thread.stop(scope.get_value())
                        >
                            <svg viewBox="0 0 24 24" aria-hidden="true">
                                <rect x="7" y="7" width="10" height="10" rx="1.6"
                                    fill="currentColor" />
                            </svg>
                        </button>
                    }
                    .into_any()
                } else {
                    view! {
                        <button
                            type="submit"
                            class="send"
                            aria-label="Send"
                            disabled=move || {
                                draft.with(|text| text.trim().is_empty())
                                    && attached.with(Option::is_none)
                            }
                        >
                            <svg viewBox="0 0 24 24" aria-hidden="true">
                                <path d="M12 19V5M5.5 11.5L12 5l6.5 6.5" fill="none"
                                    stroke="currentColor" stroke-width="2.2"
                                    stroke-linecap="round" stroke-linejoin="round" />
                            </svg>
                        </button>
                    }
                    .into_any()
                }}
            </form>
        </section>
    }
}

/// The two ways a model can answer, as the Settings card shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Local,
    Cloud,
    Subscription,
}

/// Which side of the Settings card is showing. `None` until the first status says which model
/// is in use; after that only a click on the slider changes it. Kept by the shell, because
/// the card is drawn again each time its row opens, and would otherwise choose again.
#[derive(Debug, Clone, Copy)]
pub struct ModelSide(pub RwSignal<Option<Side>>);

/// The side the card opens on: the one whose model is in use, and this machine when none is.
fn first_side(mode: &str) -> Side {
    match mode {
        "cloud" => Side::Cloud,
        "subscription" => Side::Subscription,
        _ => Side::Local,
    }
}

/// Whether the connection `id` is set up.
fn set_up(status: Option<AssistantStatus>, id: &str) -> bool {
    status.is_some_and(|status| status.connections.iter().any(|one| one.id == id))
}

/// What Settings says of Claude Code, in a few words.
fn claude_words(sub: &api::SubscriptionStatus) -> String {
    let version = sub.version.clone().unwrap_or_default();
    match sub.state.as_str() {
        "not_found" => "Claude Code is not installed".to_owned(),
        "too_old" => format!(
            "Claude Code {version} is too old. Irori needs version {} or later. Run `claude \
             update` in a terminal.",
            sub.min_version
        ),
        "installed" => format!(
            "Irori found Claude Code {version}. Irori did not check the sign-in. Click Check \
             again."
        ),
        "not_signed_in" => "Claude Code is not signed in".to_owned(),
        "ready" => format!("Ready (Claude Code {version})"),
        "broken" => sub.problem.clone(),
        _ => "Irori checks Claude Code…".to_owned(),
    }
}

/// What the Assistant row of Settings opens to. Always there; a model is optional.
#[component]
pub fn Section() -> impl IntoView {
    let assistant = expect_context::<Assistant>();
    let shown = expect_context::<ModelSide>().0;
    let side = Memo::new(move |_| shown.get().unwrap_or(Side::Local));
    let local_tag = RwSignal::new("qwen3:1.7b".to_owned());
    let preset = RwSignal::new("openai".to_owned());
    let base_url = RwSignal::new(String::new());
    let model = RwSignal::new(String::new());
    let claude_model = RwSignal::new(String::new());
    // The line the installer printed last, and whether its steps are being asked about.
    let claude_line = RwSignal::new(String::new());
    let confirming = RwSignal::new(false);
    let api_key = RwSignal::new(String::new());
    // As typed: a number of tokens, checked when it is applied.
    let context = RwSignal::new(String::new());
    let instructions = RwSignal::new(String::new());
    let loaded = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let progress = RwSignal::new(None::<Progress>);
    let removing = RwSignal::new(false);
    // The model being loaded or unloaded right now, which on a small machine takes a while.
    let holding = RwSignal::new(None::<String>);
    let log_open = expect_context::<ModelLog>().0;
    let trouble = RwSignal::new(None::<String>);

    // The fields, as Irori has them. The slider is not one of them: nothing Irori answers
    // moves it.
    let apply = move |status: &AssistantStatus| {
        local_tag.set(status.local_tag.clone());
        preset.set(status.preset.clone());
        base_url.set(status.base_url.clone());
        model.set(status.cloud_model.clone());
        claude_model.set(status.subscription.model.clone());
    };

    // The fields follow the first status to arrive, and after that only what this card saved:
    // the slow poll must not write over something half typed.
    Effect::new(move |_| {
        if loaded.get_untracked() {
            return;
        }
        if let Some(status) = assistant.0.get() {
            apply(&status);
            context.set(status.local_context.to_string());
            instructions.set(status.instructions.clone());
            loaded.set(true);
            if shown.get_untracked().is_none() {
                shown.set(Some(first_side(&status.mode)));
            }
        }
    });

    spawn_local(async move {
        match api::fetch_assistant().await {
            Ok(status) => assistant.0.set(Some(status)),
            Err(error) => trouble.set(Some(error)),
        }
    });

    // Every change goes through here: one at a time, and the card shows what came back.
    // `saved` is whether the fields themselves were what was sent: only then are they read
    // back, so loading or deleting a model leaves a half-typed field alone.
    let change =
        move |work: std::pin::Pin<Box<dyn Future<Output = Result<AssistantStatus, String>>>>,
              saved: bool| {
            if busy.get_untracked() {
                return;
            }
            busy.set(true);
            trouble.set(None);
            spawn_local(async move {
                match work.await {
                    Ok(status) => {
                        if saved {
                            apply(&status);
                            api_key.set(String::new());
                        }
                        assistant.0.set(Some(status));
                    }
                    Err(error) => trouble.set(Some(error)),
                }
                removing.set(false);
                holding.set(None);
                busy.set(false);
                // Memory a model let go of is counted a moment later. Look once more, so the
                // bar and what fits are not judged on the reading from before.
                gloo_timers::future::sleep(std::time::Duration::from_secs(2)).await;
                if let Ok(status) = api::fetch_assistant().await {
                    assistant.0.try_set(Some(status));
                }
            });
        };
    let save = move |body: serde_json::Value| {
        change(
            Box::pin(async move { api::save_assistant(&body).await }),
            true,
        );
    };

    // Installing Ollama alone (`with_model` false), or downloading a model, which installs
    // Ollama first when it is missing.
    let fetch = move |with_model: bool| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        trouble.set(None);
        progress.set(Some(Progress::default()));
        let tag = local_tag.get_untracked();
        spawn_local(async move {
            let pulled = if with_model {
                api::assistant_pull(&tag, |step| progress.set(Some(step))).await
            } else {
                api::assistant_install(|step| progress.set(Some(step))).await
            };
            if let Err(error) = pulled {
                trouble.set(Some(error));
            }
            if let Ok(status) = api::fetch_assistant().await {
                apply(&status);
                assistant.0.set(Some(status));
            }
            progress.set(None);
            busy.set(false);
        });
    };

    let status = move || assistant.0.get();
    // What is typed and isn't yet what Irori has: only then is there something to save.
    let context_changed = move || {
        status().is_some_and(|status| context.get().trim() != status.local_context.to_string())
    };
    let instructions_changed =
        move || status().is_some_and(|status| instructions.get().trim() != status.instructions);
    // These two are saved on their own, and only their own field is read back: a model or
    // a key half typed in the form beside them stays as it was typed.
    let apply_context = move || match context.get_untracked().trim().parse::<u64>() {
        Ok(tokens) => change(
            Box::pin(async move {
                let status = api::save_assistant(&serde_json::json!({ "context": tokens })).await?;
                context.set(status.local_context.to_string());
                Ok(status)
            }),
            false,
        ),
        Err(_) => trouble.set(Some(
            "A context is a number of tokens, such as 8192.".into(),
        )),
    };
    let save_instructions = move || {
        let text = instructions.get_untracked();
        change(
            Box::pin(async move {
                let status =
                    api::save_assistant(&serde_json::json!({ "instructions": text })).await?;
                instructions.set(status.instructions.clone());
                Ok(status)
            }),
            false,
        );
    };
    let has_key = move || status().is_some_and(|status| status.credential == "set");
    // The cloud model as it was saved is shown, not offered for typing: the fields are still,
    // the key is a row of dots, and Save has gone, so there is no wondering whether it took.
    // `changing` is somebody having asked to type in them again.
    let changing = RwSignal::new(false);
    let settled = move || has_key() && set_up(status(), "cloud") && !changing.get();
    // Whether the model that was saved answers: being asked, and what came of it.
    let checking = RwSignal::new(false);
    let answered = RwSignal::new(None::<Result<(), String>>);
    let check = move || {
        if checking.get_untracked() {
            return;
        }
        checking.set(true);
        answered.set(None);
        spawn_local(async move {
            let result = api::assistant_check().await;
            // A model that doesn't answer is one to go back and put right.
            changing.set(result.is_err());
            answered.set(Some(result));
            checking.set(false);
        });
    };
    // Saving the cloud model is two things: Irori keeping it, and the model being asked one
    // small thing to find out whether the key, the name and the address are right. Only when
    // it answers do the fields go still.
    let save_cloud = move |body: serde_json::Value| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        trouble.set(None);
        answered.set(None);
        spawn_local(async move {
            match api::save_assistant(&body).await {
                Ok(status) => {
                    apply(&status);
                    api_key.set(String::new());
                    let ready = status
                        .connections
                        .iter()
                        .any(|one| one.id == "cloud" && one.ready);
                    assistant.0.set(Some(status));
                    changing.set(true);
                    if ready {
                        check();
                    }
                }
                Err(error) => trouble.set(Some(error)),
            }
            busy.set(false);
        });
    };
    // Why a set-up connection does not work, under its own fields.
    let connection_state = move |id: &'static str| {
        move || {
            let status = status()?;
            let Some(one) = status.connections.iter().find(|one| one.id == id).cloned() else {
                // A model already in memory has no Load button to set it up with.
                let loaded = status
                    .pulled
                    .iter()
                    .any(|model| model.active && model.loaded);
                return (id == "local" && loaded).then(|| {
                    view! {
                        <div class="assistant-actions end">
                            <button type="button" class="primary" disabled=move || busy.get()
                                on:click=move |_| save(serde_json::json!({ "mode": "local" }))>
                                "Use this model"
                            </button>
                        </div>
                    }
                    .into_any()
                });
            };
            // A connection that works says nothing here: the Connections list shows it.
            (!one.ready).then(|| view! { <p class="assistant-detail">{one.detail}</p> }.into_any())
        }
    };
    let ollama_up = move || status().is_some_and(|status| status.ollama == "up");
    let claude_state = move || {
        status()
            .map(|status| status.subscription.state)
            .unwrap_or_default()
    };
    // Looking at Claude Code again: its version and whether it is signed in.
    let claude_check = move || {
        change(
            Box::pin(async { api::assistant_claude_check().await }),
            false,
        );
    };
    // For the terminal, when it closes. Made here, and not in the part of the card that holds the
    // button, because that part is drawn again with each status.
    let after_terminal = Callback::new(move |()| claude_check());
    // Only after the person confirmed the steps shown.
    let claude_install = move || {
        confirming.set(false);
        claude_line.set("Starting".to_owned());
        change(
            Box::pin(async move {
                let installed =
                    api::assistant_claude_install(move |line| claude_line.set(line)).await;
                // Or the last line would stand by every later spinner.
                claude_line.try_set(String::new());
                installed?;
                api::assistant_claude_check().await
            }),
            false,
        );
    };
    // Opening the Claude side looks at the install, so what it says is current.
    Effect::new(move |previous: Option<Option<Side>>| {
        // Nothing until the first status is in, so that the first look is not skipped.
        let now = loaded.get().then(|| side.get());
        if now == Some(Side::Subscription) && previous != Some(now) {
            claude_check();
        }
        now
    });
    // The models the provider says its key can use, suggested in the model box. Irori asks,
    // with the key typed or the one it keeps; an answer for fields since changed is dropped.
    let suggested = RwSignal::new(Vec::<String>::new());
    let list_models = move || {
        let asked = (preset.get_untracked(), base_url.get_untracked());
        let mut fields = serde_json::json!({ "preset": asked.0, "base_url": asked.1 });
        let typed = api_key.get_untracked();
        if !typed.trim().is_empty() {
            fields["api_key"] = serde_json::Value::String(typed);
        }
        spawn_local(async move {
            let models = api::assistant_models(&fields).await;
            // Also dropped when the form has gone by now.
            if preset.try_get_untracked().as_ref() == Some(&asked.0)
                && base_url.try_get_untracked().as_ref() == Some(&asked.1)
            {
                suggested.set(models);
            }
        });
    };
    // Asked again whenever the provider changes, and once the fields can be typed in.
    Effect::new(move |_| {
        preset.track();
        if loaded.get() && side.get() == Side::Cloud && !settled() {
            suggested.set(Vec::new());
            list_models();
        }
    });

    view! {
        <div class="assistant-card">
            <p class="muted small">
                "The assistant answers questions about the home. It uses a local model, a cloud API \
                 or your Claude subscription. It cannot control devices. Until a model is ready, \
                 Ask opens this section."
            </p>
            {move || trouble.get().map(|why| view! { <p class="banner">{why}</p> })}
            // Each tab sets up one source of answers. What follows the box is for all of them.
            <div class="assistant-setup">
            <span class="label">"SET UP A CONNECTION"</span>
            <div
                class="modes"
                role="radiogroup"
                aria-label="Where the model runs"
                style=move || format!("--n: 3; --at: {}", match side.get() {
                    Side::Local => 0,
                    Side::Cloud => 1,
                    Side::Subscription => 2,
                })
            >
                <span class="modes-thumb"></span>
                {[
                    (Side::Local, "local", "On this machine"),
                    (Side::Cloud, "cloud", "Cloud model"),
                    (Side::Subscription, "subscription", "Claude subscription"),
                ]
                    .into_iter()
                    .map(|(which, mode, words)| view! {
                        <button
                            type="button"
                            role="radio"
                            class:on=move || side.get() == which
                            aria-checked=move || (side.get() == which).to_string()
                            on:click=move |_| shown.set(Some(which))
                        >
                            {words}
                            {move || set_up(status(), mode).then(|| {
                                let title = if status().is_some_and(|status| status.mode == mode) {
                                    "Set up. The default."
                                } else {
                                    "Set up"
                                };
                                view! { <span class="in-use" title=title></span> }
                            })}
                        </button>
                    })
                    .collect_view()}
            </div>
            {move || match side.get() {
                Side::Local => view! {
                    <div class="mode-body about-form">
                        // Ollama first: it is what runs a model, so it comes before there is
                        // a model to download or load.
                        <div class="assistant-ollama">
                            <div class="field">
                                <span>"OLLAMA"</span>
                                <p class="assistant-ollama-state">
                                    {move || {
                                        let (up, managed) = status()
                                            .map_or((false, false), |status| {
                                                (status.ollama == "up", status.managed)
                                            });
                                        match (up, managed) {
                                            (true, true) => "Installed by Irori, and running.",
                                            (true, false) => {
                                                "Running. It was installed outside Irori, so it is \
                                                 yours to remove."
                                            }
                                            (false, true) => "Installed by Irori, but not running.",
                                            (false, false) => {
                                                "Not installed. Irori can install it in its own \
                                                 folder without changing the rest of the \
                                                 machine."
                                            }
                                        }
                                    }}
                                </p>
                            </div>
                            <div class="assistant-actions">
                                {move || {
                                    let (up, managed) = status().map_or((false, false), |status| {
                                        (status.ollama == "up", status.managed)
                                    });
                                    (!up).then(|| view! {
                                        <button type="button" class="primary"
                                            disabled=move || busy.get()
                                            on:click=move |_| fetch(false)>
                                            {move || match (progress.get().is_some(), managed) {
                                                (true, _) => "Working…",
                                                (false, true) => "Start Ollama",
                                                (false, false) => "Install Ollama",
                                            }}
                                        </button>
                                    })
                                }}
                                {move || status().is_some_and(|status| status.managed).then_some({
                                    move || if removing.get() {
                                        view! {
                                            <span class="small">
                                                "Remove Ollama and every model it downloaded?"
                                            </span>
                                            <button type="button" class="quiet-button"
                                                on:click=move |_| removing.set(false)>
                                                "Cancel"
                                            </button>
                                            <button type="button" class="danger-solid"
                                                disabled=move || busy.get()
                                                on:click=move |event| if crate::modal::on_its_own(&event) { change(Box::pin(api::assistant_uninstall()), false) }>
                                                "Uninstall"
                                            </button>
                                        }
                                        .into_any()
                                    } else {
                                        view! {
                                            <button type="button" class="quiet-button"
                                                on:click=move |_| log_open.set(true)>
                                                "Model log"
                                            </button>
                                            <button type="button" class="quiet-button danger"
                                                disabled=move || busy.get()
                                                on:click=move |_| removing.set(true)>
                                                "Uninstall Ollama"
                                            </button>
                                        }
                                        .into_any()
                                    }
                                })}
                            </div>
                        </div>
                        <label>
                            <span>"MODEL"</span>
                            <input
                                type="text"
                                placeholder="qwen3:1.7b or https://ollama.com/library/…"
                                prop:value=move || local_tag.get()
                                on:input=move |event| local_tag.set(event_target_value(&event))
                            />
                        </label>
                        <p class="muted small">
                            "An Ollama tag, or the address of a model's page: paste a link from "
                            <a href="https://ollama.com/library" target="_blank" rel="noreferrer">
                                "ollama.com"
                            </a>
                            " or "
                            <a href="https://huggingface.co/models?library=gguf" target="_blank"
                                rel="noreferrer">"huggingface.co"</a>
                            " and it works the same. The default, qwen3:1.7b, is about 1.4 GB."
                        </p>
                        <div class="field">
                            <span>"CONTEXT"</span>
                            <div class="assistant-context">
                                <input
                                    type="number"
                                    aria-label="Context, in tokens"
                                    inputmode="numeric"
                                    step="1024"
                                    min=move || status().map(|status| status.context_min.to_string())
                                    max=move || status().map(|status| status.context_max.to_string())
                                    prop:value=move || context.get()
                                    on:input=move |event| context.set(event_target_value(&event))
                                    on:keydown=move |event: ev::KeyboardEvent| {
                                        if event.key() == "Enter" {
                                            event.prevent_default();
                                            apply_context();
                                        }
                                    }
                                />
                                <span class="muted small">"tokens"</span>
                                <button type="button" class="quiet-button"
                                    disabled=move || busy.get() || !context_changed()
                                    on:click=move |_| apply_context()>
                                    {move || if busy.get() && context_changed() { "Applying…" } else { "Apply" }}
                                </button>
                            </div>
                        </div>
                        <p class="muted small">
                            "The amount of text the model processes at once: the home's \
                             description, the conversation and the answer. A larger context uses \
                             more memory. Changing it reloads the model. Each chat shows how \
                             much context the last answer used."
                            {move || status().and_then(|status| {
                                let most = status
                                    .pulled
                                    .iter()
                                    .find(|model| model.active)?
                                    .context_most?;
                                Some(format!(
                                    " {} was made for up to {} tokens.",
                                    status.local_tag,
                                    thousands(most)
                                ))
                            })}
                        </p>
                        <div class="assistant-actions">
                            <button type="button" class="primary"
                                disabled=move || busy.get() || !ollama_up()
                                on:click=move |_| fetch(true)>
                                {move || if progress.get().is_some() { "Working…" } else { "Download" }}
                            </button>
                            {move || (!ollama_up()).then(|| view! {
                                <span class="muted small">"Install Ollama above first."</span>
                            })}
                        </div>
                        {move || progress.get().map(|step| {
                            let part = (step.total > 0)
                                .then_some(step.completed as f64 / step.total as f64);
                            view! {
                                <div class="assistant-progress" class:unknown=part.is_none()>
                                    <div class="bar">
                                        <span style=format!(
                                            "width: {:.1}%", part.unwrap_or(1.0) * 100.0
                                        )></span>
                                    </div>
                                    <span>
                                        {progress_words(&step.status)}
                                        {part.map(|part| format!(" · {:.0}%", part * 100.0))}
                                    </span>
                                </div>
                            }
                        })}
                        {move || status().filter(|status| !status.pulled.is_empty()).map(|status| {
                            view! {
                                <ul class="assistant-models">
                                    {status.pulled.clone().into_iter().map(|pulled| {
                                        let held_by_others: u64 = status
                                            .pulled
                                            .iter()
                                            .filter(|other| other.loaded && other.name != pulled.name)
                                            .map(|other| other.needs)
                                            .sum();
                                        let live = pulled.active && set_up(Some(status.clone()), "local");
                                        let deleting = pulled.name.clone();
                                        let held = pulled.name.clone();
                                        let label = pulled.name.clone();
                                        let loaded = pulled.loaded;
                                        // Loaded, it fits by being there. Otherwise it needs
                                        // what it takes, and some left for the machine.
                                        // Loading it lets go of any other, so their
                                        // memory counts as room too.
                                        let room = loaded
                                            || pulled.needs + 200 * 1024 * 1024
                                                <= status.memory_free + held_by_others;
                                        view! {
                                            <li class:live=live>
                                                <span class="name">
                                                    {pulled.name.clone()}
                                                    {loaded.then(|| view! {
                                                        <span class="loaded" title="In memory now">
                                                            "loaded"
                                                        </span>
                                                    })}
                                                </span>
                                                <span class="muted needs" class:tight=!room
                                                    title="Memory it takes once loaded">
                                                    {format!("needs {}", size(pulled.needs))}
                                                </span>
                                                <button type="button" class="quiet-button"
                                                    disabled=move || busy.get() || (!loaded && !room)
                                                    on:click={
                                                        let tag = held.clone();
                                                        move |_| {
                                                            let tag = tag.clone();
                                                            holding.set(Some(tag.clone()));
                                                            change(Box::pin(async move {
                                                                api::assistant_hold(&tag, !loaded).await
                                                            }), false);
                                                        }
                                                    }>
                                                    {move || {
                                                        let now = holding.get().as_deref() == Some(label.as_str());
                                                        match (now, loaded) {
                                                            (true, true) => "Unloading…",
                                                            (true, false) => "Loading…",
                                                            (false, true) => "Unload",
                                                            (false, false) => "Load",
                                                        }
                                                    }}
                                                </button>
                                                {live.then(|| view! {
                                                    <span class="in-use-word">"in use"</span>
                                                })}
                                                <button type="button" class="quiet-button danger"
                                                    disabled=move || busy.get()
                                                    on:click=move |_| {
                                                        let tag = deleting.clone();
                                                        change(Box::pin(async move {
                                                            api::assistant_forget(&tag).await
                                                        }), false);
                                                    }>
                                                    "Delete"
                                                </button>
                                            </li>
                                        }
                                    }).collect_view()}
                                </ul>
                                {(status.memory_total > 0).then(|| {
                                    let used = status.memory_total.saturating_sub(status.memory_free);
                                    let part = used as f64 / status.memory_total as f64 * 100.0;
                                    view! {
                                        <div class="assistant-memory">
                                            <div class="bar"><span style=format!("width: {part:.1}%")></span></div>
                                            <span>
                                                {format!(
                                                    "{} of memory free, of {}",
                                                    size(status.memory_free),
                                                    size(status.memory_total)
                                                )}
                                            </span>
                                        </div>
                                    }
                                })}
                            }
                        })}
                        {connection_state("local")}
                    </div>
                }
                .into_any(),
                Side::Cloud => view! {
                    <form class="mode-body about-form" on:submit=move |event: ev::SubmitEvent| {
                        event.prevent_default();
                        let mut body = serde_json::json!({
                            "preset": preset.get_untracked(),
                            "base_url": base_url.get_untracked(),
                            "model": model.get_untracked(),
                        });
                        if !api_key.get_untracked().is_empty() {
                            body["api_key"] = serde_json::Value::String(api_key.get_untracked());
                        }
                        // A new connection becomes the default. Saving one again leaves it.
                        if !set_up(status(), "cloud") {
                            body["mode"] = "cloud".into();
                        }
                        save_cloud(body);
                    }>
                        <div class="field">
                            <span>"PROVIDER"</span>
                            {crate::choices::choices(
                                "Provider",
                                [
                                    ("openai", "OpenAI"),
                                    ("anthropic", "Anthropic"),
                                    ("grok", "Grok"),
                                    ("compatible", "OpenAI-compatible"),
                                ]
                                .into_iter()
                                .map(|(value, words)| (value.to_owned(), words.to_owned()))
                                .collect(),
                                move || Some(preset.get()),
                                move || busy.get() || checking.get() || settled(),
                                move |next| {
                                    if let Some(url) = preset_url(&next) {
                                        base_url.set(url.to_owned());
                                    }
                                    preset.set(next);
                                },
                            )}
                        </div>
                        <label>
                            <span>"ENDPOINT"</span>
                            <input
                                type="url"
                                disabled=move || settled() || checking.get()
                                prop:value=move || base_url.get()
                                on:input=move |event| base_url.set(event_target_value(&event))
                                on:change=move |_| list_models()
                            />
                        </label>
                        <label>
                            <span>"MODEL"</span>
                            // Suggestions, not a choice: an endpoint that can't list its
                            // models, or a model its list leaves out, is still typed.
                            <input
                                type="text"
                                list="assistant-cloud-models"
                                autocomplete="off"
                                disabled=move || settled() || checking.get()
                                placeholder=move || {
                                    let offered = suggested.get().len();
                                    if offered == 0 {
                                        String::new()
                                    } else {
                                        format!("Type, or pick one of the {offered} it offers")
                                    }
                                }
                                prop:value=move || model.get()
                                on:input=move |event| model.set(event_target_value(&event))
                            />
                            <datalist id="assistant-cloud-models">
                                {move || suggested.get().into_iter().map(|name| view! {
                                    <option value=name></option>
                                }).collect_view()}
                            </datalist>
                        </label>
                        <label>
                            <span>"API KEY"</span>
                            <input
                                type="password"
                                autocomplete="off"
                                disabled=move || settled() || checking.get()
                                placeholder=move || {
                                    if settled() {
                                        "•••••••••••••••• saved, and hidden"
                                    } else if has_key() {
                                        "Saved. Leave blank to keep it."
                                    } else {
                                        ""
                                    }
                                }
                                prop:value=move || api_key.get()
                                on:input=move |event| api_key.set(event_target_value(&event))
                                on:change=move |_| list_models()
                            />
                        </label>
                        {move || key_page(&preset.get()).map(|page| view! {
                            <p class="muted small">
                                "Make a key at "
                                <a href=page target="_blank" rel="noreferrer">{page_host(page)}</a>
                                "."
                            </p>
                        })}
                        <p class="muted small">
                            "A cloud model sends data to the provider: each question, with device \
                             names and states, automations, the floorplan, Irori's settings and \
                             log lines. The key is stored on this machine and is not shown \
                             again."
                        </p>
                        {connection_state("cloud")}
                        // What came of asking the model: on its way, there, or why not.
                        {move || if checking.get() {
                            view! {
                                <p class="model-check asking" aria-live="polite">
                                    <span class="dots"><i></i><i></i><i></i></span>
                                    "Saved. Testing " {model.get()} " for a response"
                                </p>
                            }.into_any()
                        } else {
                            match answered.get() {
                                Some(Ok(())) => view! {
                                    <p class="model-check there" aria-live="polite">
                                        <svg viewBox="0 0 24 24" aria-hidden="true">
                                            <circle cx="12" cy="12" r="9.5" pathLength="1" />
                                            <path d="M7.5 12.5l3 3 6-6.5" pathLength="1" />
                                        </svg>
                                        <span>
                                            <b>{model.get()}</b>
                                            "responded. The key is valid and is stored on this \
                                             machine."
                                        </span>
                                    </p>
                                }.into_any(),
                                Some(Err(why)) => view! {
                                    <p class="model-check not-there" role="alert">
                                        <span>
                                            "Saved, but " <b>{model.get()}</b> " did not answer: "
                                            {why}
                                        </span>
                                    </p>
                                }.into_any(),
                                None => ().into_any(),
                            }
                        }}
                        <div class="assistant-actions end">
                            {move || has_key().then(|| view! {
                                <button type="button" class="quiet-button danger"
                                    disabled=move || busy.get() || checking.get()
                                    on:click=move |_| {
                                        // The key going takes the cloud model with it. The
                                        // other connections stay.
                                        let body = serde_json::json!({
                                            "api_key": "",
                                            "remove": "cloud",
                                        });
                                        answered.set(None);
                                        changing.set(false);
                                        save(body);
                                    }>
                                    "Remove credentials"
                                </button>
                            })}
                            {move || if settled() {
                                view! {
                                    <button type="button" class="quiet-button"
                                        disabled=move || checking.get()
                                        on:click=move |_| check()>
                                        "Check again"
                                    </button>
                                    <button type="button" class="quiet-button"
                                        disabled=move || checking.get()
                                        on:click=move |_| {
                                            answered.set(None);
                                            changing.set(true);
                                        }>
                                        "Change"
                                    </button>
                                }.into_any()
                            } else {
                                view! {
                                    // Backing out of a change puts the fields back as Irori
                                    // has them.
                                    {move || (changing.get() && has_key()
                                        && set_up(status(), "cloud"))
                                        .then(|| view! {
                                            <button type="button" class="quiet-button"
                                                disabled=move || busy.get() || checking.get()
                                                on:click=move |_| {
                                                    if let Some(status) = status() {
                                                        apply(&status);
                                                    }
                                                    api_key.set(String::new());
                                                    answered.set(None);
                                                    changing.set(false);
                                                }>
                                                "Cancel"
                                            </button>
                                        })}
                                    <button type="submit" class="primary"
                                        disabled=move || busy.get() || checking.get()>
                                        {move || if busy.get() {
                                            "Saving…"
                                        } else if checking.get() {
                                            "Checking…"
                                        } else {
                                            "Save"
                                        }}
                                    </button>
                                }.into_any()
                            }}
                        </div>
                    </form>
                }
                .into_any(),
                Side::Subscription => view! {
                    <form class="mode-body about-form" on:submit=move |event: ev::SubmitEvent| {
                        event.prevent_default();
                        let mut body = serde_json::json!({
                            "subscription_model": claude_model.get_untracked(),
                        });
                        if !set_up(status(), "subscription") {
                            body["mode"] = "subscription".into();
                        }
                        save(body);
                    }>
                        <p class="muted small">
                            "Irori runs the Claude Code program on this machine and sends your questions to it. \
                             Claude Code keeps your Claude sign-in. Irori does not read, copy or keep \
                             the sign-in. Irori does not connect to Anthropic. Use this only for \
                             yourself, on your own machine. The Anthropic terms for your plan apply. \
                             Each answer counts against the usage limits of your plan."
                        </p>
                        <div class="field">
                            <span>"CLAUDE CODE"</span>
                            <p class="assistant-ollama-state"
                                class:ok=move || claude_state() == "ready">
                                {move || status()
                                    .map(|status| claude_words(&status.subscription))
                                    .unwrap_or_default()}
                            </p>
                        </div>
                        // Not there, or too old: Irori offers to install it, and shows what
                        // that does before it does anything.
                        {move || {
                            let sub = status().map(|status| status.subscription)?;
                            if !matches!(sub.state.as_str(), "not_found" | "too_old") {
                                return None;
                            }
                            if !sub.can_install {
                                return Some(view! {
                                    <p class="muted small">
                                        "Irori can install Claude Code only on macOS and Linux. Obey the instructions \
                                         at "
                                        <a href="https://code.claude.com/docs/en/setup"
                                            target="_blank" rel="noopener">
                                            "code.claude.com/docs/en/setup"
                                        </a>
                                        "."
                                    </p>
                                }.into_any());
                            }
                            if !confirming.get() {
                                return Some(view! {
                                    <div class="assistant-actions">
                                        <button type="button" class="quiet-button"
                                            disabled=move || busy.get()
                                            on:click=move |_| confirming.set(true)>
                                            "Install Claude Code…"
                                        </button>
                                        <button type="button" class="quiet-button"
                                            disabled=move || busy.get()
                                            on:click=move |_| claude_check()>
                                            "Check again"
                                        </button>
                                    </div>
                                }.into_any());
                            }
                            Some(view! {
                                <div class="assistant-ollama">
                                    <p class="muted small">"The installation does only these two steps:"</p>
                                    <ol class="muted small">
                                        {sub.install_steps.into_iter()
                                            .map(|step| view! { <li>{step}</li> })
                                            .collect_view()}
                                    </ol>
                                    <p class="muted small">
                                        "Irori does not sign you in. After the installation, run `claude auth login` \
                                         in a terminal."
                                    </p>
                                    <div class="assistant-actions">
                                        <button type="button" class="primary"
                                            disabled=move || busy.get()
                                            on:click=move |_| claude_install()>
                                            "Install"
                                        </button>
                                        <button type="button" class="quiet-button"
                                            on:click=move |_| confirming.set(false)>
                                            "Cancel"
                                        </button>
                                    </div>
                                </div>
                            }.into_any())
                        }}
                        {move || (busy.get() && !claude_line.get().is_empty()).then(|| view! {
                            <p class="model-check asking" aria-live="polite">
                                <span class="dots"><i></i><i></i><i></i></span>
                                {claude_line.get()}
                            </p>
                        })}
                        // Installed but not signed in: signing in is the person's to do.
                        {move || (claude_state() == "not_signed_in").then(|| {
                            let command = status()
                                .map(|status| status.subscription.login_command)
                                .unwrap_or_default();
                            let terminal = status().is_some_and(|status| status.subscription.terminal);
                            view! {
                                <div class="assistant-ollama">
                                    <p class="muted small">
                                        {if terminal {
                                            "Sign in one time with this command. You can run it in Irori's \
                                             terminal, or in a terminal on the Irori machine with the Irori \
                                             user account."
                                        } else {
                                            "Sign in one time with this command. Run it in a terminal on the \
                                             Irori machine with the Irori user account."
                                        }}
                                    </p>
                                    <p><code>{command.clone()}</code></p>
                                    <div class="assistant-actions">
                                        {terminal.then(|| view! {
                                            <TerminalButton
                                                label="Open terminal"
                                                command=command
                                                on_close=after_terminal />
                                        })}
                                        <button type="button" class="quiet-button"
                                            disabled=move || busy.get()
                                            on:click=move |_| claude_check()>
                                            "Check again"
                                        </button>
                                    </div>
                                </div>
                            }
                        })}
                        // Where Irori cannot install it (Windows), "Check again" is how the
                        // person says that they installed it themselves.
                        {move || (matches!(claude_state().as_str(), "broken" | "installed")
                            || matches!(claude_state().as_str(), "too_old" | "not_found")
                                && !status().is_some_and(|status| status.subscription.can_install))
                            .then(|| view! {
                                <div class="assistant-actions">
                                    <button type="button" class="quiet-button"
                                        disabled=move || busy.get()
                                        on:click=move |_| claude_check()>
                                        "Check again"
                                    </button>
                                </div>
                            })}
                        // Which model, when Claude Code is there to use.
                        {move || (claude_state() == "ready").then(|| {
                            let sub = status().map(|status| status.subscription).unwrap_or_default();
                            view! {
                                <label>
                                    <span>"MODEL"</span>
                                    <input type="text" list="claude-models" autocomplete="off"
                                        placeholder="Claude Code default"
                                        prop:value=move || claude_model.get()
                                        on:input=move |event| claude_model.set(event_target_value(&event)) />
                                    <datalist id="claude-models">
                                        {sub.models.into_iter()
                                            .map(|name| view! { <option value=name></option> })
                                            .collect_view()}
                                    </datalist>
                                </label>
                                <p class="muted small">
                                    "Each question goes to Claude through your subscription. Device names and \
                                     states, automations, the floorplan, Irori settings and log lines go \
                                     with it. You cannot draw a floor from a picture or a PDF with this \
                                     option, because Irori sends only text."
                                </p>
                                <div class="assistant-actions end">
                                    <button type="button" class="quiet-button"
                                        disabled=move || busy.get()
                                        on:click=move |_| claude_check()>
                                        "Check again"
                                    </button>
                                    <button type="submit" class="primary" disabled=move || busy.get()>
                                        {move || if set_up(status(), "subscription") {
                                            "Save"
                                        } else {
                                            "Use my Claude subscription"
                                        }}
                                    </button>
                                </div>
                            }
                        })}
                        {connection_state("subscription")}
                    </form>
                }
                .into_any(),
            }}
            </div>
            // Which of the set-up connections a chat can use, and which answers first.
            {move || {
                let status = status().filter(|status| {
                    status.mode != "off" && !status.connections.is_empty()
                })?;
                let mode = status.mode.clone();
                let has_local = status.connections.iter().any(|one| one.id == "local");
                Some(view! {
                    <div class="assistant-connections about-form">
                        <span class="label">"CONNECTIONS"</span>
                        <ul class="assistant-models">
                            {status.connections.into_iter().map(|one| {
                                let id = one.id.clone();
                                let default = one.id == mode;
                                let name = match (one.id.as_str(), one.model.is_empty()) {
                                    ("local", false) => format!("On this machine: {}", one.model),
                                    ("local", true) => "On this machine".to_owned(),
                                    ("cloud", false) => format!("Cloud model: {}", one.model),
                                    ("cloud", true) => "Cloud model".to_owned(),
                                    (_, false) => format!("Claude subscription: {}", one.model),
                                    _ => "Claude subscription".to_owned(),
                                };
                                let (make, take) = (id.clone(), id);
                                view! {
                                    <li class:live=default>
                                        <span class="name">{name}</span>
                                        {default.then(|| view! {
                                            <span class="loaded">"default"</span>
                                        })}
                                        <span class="needs" class:tight=!one.ready
                                            title=one.detail.clone()>
                                            {if one.ready { "ready" } else { "not ready" }}
                                        </span>
                                        {(!default).then(|| view! {
                                            <button type="button" class="quiet-button"
                                                disabled=move || busy.get()
                                                on:click=move |_| save(
                                                    serde_json::json!({ "mode": make.clone() }))>
                                                "Make default"
                                            </button>
                                        })}
                                        <button type="button" class="quiet-button"
                                            disabled=move || busy.get()
                                            on:click=move |_| save(
                                                serde_json::json!({ "remove": take.clone() }))>
                                            "Remove"
                                        </button>
                                    </li>
                                }
                            }).collect_view()}
                        </ul>
                        <p class="muted small">
                            "A chat can use any of the connections set up above. The default answers first. Anybody who \
                             can ask a question can select any of them, including a cloud model \
                             that costs you money."
                        </p>
                        {has_local.then(|| view! {
                            <p class="muted small">
                                "The local model stays loaded, also when chats use a different \
                                 connection. Remove it here to free its memory."
                            </p>
                        })}
                        <div class="assistant-actions end">
                            <button type="button" class="quiet-button danger"
                                title="Removes every connection. You can set up each one again \
                                       later, one at a time."
                                disabled=move || busy.get()
                                on:click=move |_| save(serde_json::json!({ "mode": "off" }))>
                                "Turn the assistant off"
                            </button>
                        </div>
                    </div>
                })
            }}
            // Whichever model answers, and before one does: what it is told to keep to.
            <form class="assistant-instructions about-form" on:submit=move |event: ev::SubmitEvent| {
                event.prevent_default();
                save_instructions();
            }>
                <label>
                    <span>"INSTRUCTIONS"</span>
                    <textarea
                        rows="4"
                        placeholder="Answer in Spanish. Call the living room “the lounge”. One sentence unless I ask for more."
                        maxlength=move || status().map(|status| status.instructions_max.to_string())
                        prop:value=move || instructions.get()
                        on:input=move |event| instructions.set(event_target_value(&event))
                    ></textarea>
                </label>
                <p class="muted small">
                    "Instructions the assistant reads before every question, in every chat and \
                     with every connection: \
                     answer style, names to use and priorities. They do not give it control of \
                     devices. For a local model, they use part of the context."
                </p>
                <div class="assistant-actions end">
                    <span class="muted small">
                        {move || {
                            let most = status().map_or(0, |status| status.instructions_max);
                            format!("{} / {most}", instructions.with(|text| text.trim().chars().count()))
                        }}
                    </span>
                    <button type="submit" class="primary"
                        disabled=move || busy.get() || !instructions_changed()>
                        "Save instructions"
                    </button>
                </div>
            </form>
        </div>
    }
}

/// How the assistant stands, for the heading of its row in Settings: the model that answers,
/// or that none does yet.
pub fn state() -> AnyView {
    let assistant = expect_context::<Assistant>();
    (move || {
        assistant.0.get().map(|status| {
            if status.mode == "off" || status.connections.is_empty() {
                return view! { <span>"not set"</span> }.into_any();
            }
            // Every set-up connection, the default first. Those that work are orange.
            let mut shown = status.connections.clone();
            shown.sort_by_key(|one| one.id != status.mode);
            let last = shown.len() - 1;
            shown
                .into_iter()
                .enumerate()
                .map(|(at, one)| {
                    let name = match (one.id.as_str(), one.model.is_empty()) {
                        (_, false) if one.id == "subscription" => format!("Claude {}", one.model),
                        (_, false) => one.model.clone(),
                        ("subscription", true) => "Claude".to_owned(),
                        ("local", true) => "local model".to_owned(),
                        _ => "cloud model".to_owned(),
                    };
                    let words = if one.ready {
                        name
                    } else {
                        format!("{name} (not ready)")
                    };
                    view! {
                        <span class:set=one.ready>{words}</span>
                        {(at < last).then_some(", ")}
                    }
                })
                .collect_view()
                .into_any()
        })
    })
    .into_any()
}

/// How much of its context a conversation has taken, as the chat's heading shows it: the
/// words, and the share of the whole where the whole is known.
fn context_words(used: api::AssistantContext) -> (String, Option<f64>) {
    match used.size.filter(|size| *size > 0) {
        Some(size) => {
            #[allow(clippy::cast_precision_loss)]
            let part = (used.used as f64 / size as f64 * 100.0).min(100.0);
            (format!("{part:.0}%"), Some(part))
        }
        None => (format!("{} tokens", thousands(used.used)), None),
    }
}

/// The same in a sentence, for the pointer resting on it.
fn context_title(used: api::AssistantContext) -> String {
    match used.size.filter(|size| *size > 0) {
        Some(size) => format!(
            "The last answer used {} of the model's {} context tokens. Near the limit, older \
             messages are dropped. Clear starts a new chat.",
            thousands(used.used),
            thousands(size)
        ),
        None => format!(
            "The last answer used {} tokens. The provider does not report the context size of a \
             cloud model.",
            thousands(used.used)
        ),
    }
}

/// A count of tokens, short: `812`, `1.5k`, `12k`.
fn thousands(n: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let k = n as f64 / 1000.0;
    if n < 1000 {
        n.to_string()
    } else if k < 10.0 {
        format!("{k:.1}k")
    } else {
        format!("{k:.0}k")
    }
}

/// Seconds as a short clock: `8 s`, `1:05`.
fn clock(seconds: u32) -> String {
    if seconds < 60 {
        format!("{seconds} s")
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

/// Ollama's progress line, in the words the card uses.
fn progress_words(status: &str) -> String {
    if status.is_empty() {
        "Starting".to_owned()
    } else if status.starts_with("pulling manifest") {
        "Finding the model".to_owned()
    } else if status.starts_with("pulling") {
        "Downloading the model".to_owned()
    } else if status.starts_with("verifying") {
        "Checking the download".to_owned()
    } else if status.starts_with("loading") {
        "Loading the model into memory".to_owned()
    } else if status == "success" {
        "Done".to_owned()
    } else {
        let mut words = status.to_owned();
        if let Some(first) = words.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        words
    }
}

fn size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let bytes = bytes as f64;
    if bytes >= 1024.0 * MB {
        format!("{:.1} GB", bytes / (1024.0 * MB))
    } else {
        format!("{:.0} MB", bytes / MB)
    }
}

fn preset_url(preset: &str) -> Option<&'static str> {
    match preset {
        "openai" => Some("https://api.openai.com/v1"),
        "anthropic" => Some("https://api.anthropic.com"),
        "grok" => Some("https://api.x.ai/v1"),
        _ => None,
    }
}

/// Where a provider's API keys are made, kept beside [`preset_url`] so a provider that moves
/// is put right in one place. An OpenAI-compatible endpoint is anybody's, with no page to name.
fn key_page(preset: &str) -> Option<&'static str> {
    match preset {
        "openai" => Some("https://platform.openai.com/api-keys"),
        "anthropic" => Some("https://platform.claude.com/settings/keys"),
        "grok" => Some("https://console.x.ai/"),
        _ => None,
    }
}

/// `https://platform.openai.com/api-keys` said as `platform.openai.com`.
fn page_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_provider_with_an_endpoint_names_where_its_keys_are_made() {
        for preset in ["openai", "anthropic", "grok", "compatible"] {
            assert_eq!(
                preset_url(preset).is_some(),
                key_page(preset).is_some(),
                "{preset}"
            );
        }
        assert_eq!(
            key_page("openai").map(page_host),
            Some("platform.openai.com")
        );
        assert_eq!(key_page("grok").map(page_host), Some("console.x.ai"));
    }

    #[test]
    fn progress_is_said_in_the_cards_own_words() {
        assert_eq!(
            progress_words("pulling 6f96e01a3f55"),
            "Downloading the model"
        );
        assert_eq!(progress_words("installing Ollama"), "Installing Ollama");
        assert_eq!(progress_words(""), "Starting");
        assert_eq!(size(1_400_000_000), "1.3 GB");
        assert_eq!(size(300 * 1024 * 1024), "300 MB");
    }

    #[test]
    fn a_chat_says_what_share_of_the_context_it_took_where_the_whole_is_known() {
        let local = api::AssistantContext {
            used: 1536,
            size: Some(4096),
        };
        assert_eq!(context_words(local), ("38%".to_owned(), Some(37.5)));
        assert!(context_title(local).contains("1.5k of the model's 4.1k context tokens"));
        // More than the whole is still only all of it.
        let over = api::AssistantContext {
            used: 5000,
            size: Some(4096),
        };
        assert_eq!(context_words(over).0, "100%");
        let cloud = api::AssistantContext {
            used: 12_400,
            size: None,
        };
        assert_eq!(context_words(cloud), ("12k tokens".to_owned(), None));
        assert_eq!(thousands(812), "812");
    }

    #[test]
    fn a_chat_falls_back_when_what_it_chose_is_gone() {
        let one = |id: &str, ready: bool| api::Connection {
            id: id.to_owned(),
            ready,
            efforts: vec!["low".to_owned()],
            ..api::Connection::default()
        };
        let status = AssistantStatus {
            mode: "cloud".to_owned(),
            connections: vec![
                one("local", false),
                one("subscription", true),
                one("cloud", true),
            ],
            ..AssistantStatus::default()
        };
        let mut pick = Pick {
            connection: "subscription".to_owned(),
            efforts: HashMap::from([("subscription".to_owned(), "max".to_owned())]),
        };
        let chosen = pick.connection(&status).expect("one is set up");
        assert_eq!(chosen.id, "subscription");
        assert_eq!(pick.effort(chosen), None, "an effort the model lost");
        // Not ready is kept, so the question fails here and does not go to the cloud.
        pick.connection = "local".to_owned();
        assert_eq!(pick.connection(&status).expect("still set up").id, "local");
        pick.connection = "gone".to_owned();
        assert_eq!(pick.connection(&status).expect("the default").id, "cloud");
    }

    #[test]
    fn the_card_opens_on_the_model_in_use_and_on_this_machine_when_none_is() {
        assert_eq!(first_side("cloud"), Side::Cloud);
        assert_eq!(first_side("local"), Side::Local);
        assert_eq!(first_side("off"), Side::Local);
    }
}
