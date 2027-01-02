//! The assistant's files, its remembered conversations, and the call out to a model.
//!
//! Weights are not in this binary. A local model is an Ollama tag served by the Ollama
//! listening on `127.0.0.1:11434`: one the person installed, or the one Irori downloads on
//! request (`ollama.rs`). A cloud model is an endpoint and a key kept in `secrets.toml`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use irori_assist::{
    AnthropicParser, AssistantFile, AutomationLine, BriefLine, CloudPreset, DEFAULT_TAG,
    ExtensionLine, HOME_CAP, Lines, Mode, OllamaParser, OpenAiParser, Piece, Place, Role,
    SettingsPicture, Shape, ToolCall, Turn as Remembered, anthropic_tools, assemble,
    automations_brief, cloud_ready, device_brief, execute_round, home_brief, library_page,
    local_context, model_tag, openai_tools, settings_brief,
};
use irori_core::Core;
use irori_types::{
    Availability, DeviceId, EntityId, EntityState, ExtensionId, FloorId, Floorplan, Level, PlanOp,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, watch};

use crate::claude;
use crate::config::{Config, EditError};
use crate::history::History;
use crate::ollama;
use crate::syslog;

const OLLAMA: &str = "http://127.0.0.1:11434";
const ASSISTANT: &str = "assistant";
/// Sent internally when the page has gone. It is not shown, and the turn is not stored.
const CLIENT_LEFT: &str = "client left";
/// How long a model or a download may say nothing before it is given up on. Long, because a
/// small machine can take minutes to load a model before the first word.
const QUIET: Duration = Duration::from_secs(300);
/// The same, for a model on this machine. It says nothing at all while it reads the question,
/// and on a Pi that reading alone takes minutes.
const QUIET_LOCAL: Duration = Duration::from_secs(900);
const WENT_QUIET: &str = "the model stopped answering";
/// How long Ollama keeps a model loaded after it was last used: until it is told to let go.
/// Loaded is what "ready" means for a local model, so it must not lapse on its own.
const KEEP_LOADED: i64 = -1;
/// How long the picture of an automation, or of Settings, may be in characters.
const AUTOMATION_BRIEF: usize = 12_000;
const SETTINGS_BRIEF: usize = 8_000;
/// One floor of the plan, in the prompt of the chat on the Floorplan page.
const PLAN_BRIEF: usize = 8_000;
/// What the chat about the whole home is handed besides the home: Irori's settings in short,
/// and a line for each automation. The model reads the rest with tools.
const GENERAL_SETTINGS: usize = 2_500;
const GENERAL_AUTOMATIONS: usize = 3_000;
/// The longest a tool's answer gets.
const TOOL_ANSWER: usize = 4_000;

/// The chat on an automation that has not been saved yet. There is no flow to read, so it
/// starts from what the person says.
const NEW_AUTOMATION: &str = "new-automation";

/// The chat about a dashboard that has not been saved yet.
const NEW_DASHBOARD: &str = "new-dashboard";

/// What the model is told in a chat about a dashboard (`docs/specs/dashboards.md`): the
/// authors' guide and the home's entities, `home`, from which it writes drafts.
fn dashboard_brief(scope: &str, fresh: bool, home: &str, now: Option<&str>) -> String {
    let own = scope.strip_prefix("dashboard:").unwrap_or_default();
    let mut brief = if scope == NEW_DASHBOARD || fresh {
        let id = if own.is_empty() {
            "an id of your choosing".to_owned()
        } else {
            format!("the id `{own}`")
        };
        format!(
            "The person is making a new dashboard: a web page that shows and controls part of \
             the home. It is empty. Ask which screen it is for and what it should show and \
             control only if you cannot tell. Pick the entities from the list below, then call \
             `propose_dashboard` with {id} and the whole dashboard. Give it a short `name` of \
             its own from what the person asked for (never \"Dashboard\"), a one-sentence \
             `description` of which screen it is for and what it shows, and an `icon` for \
             Irori's sidebar. Use only entities in the list. There is nothing to read \
             first: make the draft now, in this answer.\n"
        )
    } else {
        format!(
            "The person is looking at one of their dashboards: a web page that shows and \
             controls part of the home. It is below, as it is on their screen now. To change it, \
             write the whole dashboard again and call `propose_dashboard` with the id `{own}`. \
             Keep its name and icon unless the person asks for others. Use only entities in the \
             list below.\n"
        )
    };
    brief.push_str(
        "Nothing is saved until the person presses Save, so say in a sentence what you \
         made or changed. If `propose_dashboard` refuses it, put right what it says and \
         call it again; when it says the files are kept, call it without writing them again. Who may open it, `people`, is kept as it is: leave it out. Follow this guide exactly; above all, no inline scripts and no \
         files from the internet.\n\
         How to write it: first say in one short sentence what you are making. Then write \
         each of the page's files in your answer, every one in full, between a line \
         ```file:<path> and a line ```, like\n```file:index.html\n<!doctype html>\n…\n```\n\
         The person watches the page appear on their screen as you write it, and the files \
         are not shown in the chat. So write `index.html` first, with its <style> block at \
         the top and then every card, button and label in the page itself, with their words \
         and glyphs; then the script, only to fill in values and handle presses. Then call \
         `propose_dashboard` with the id and `dashboard`, and leave out `files`: the files \
         in your answer go with it. Every change, however small, is the whole page written \
         again this way: nothing changes on the page without it, so never say a change is \
         made unless you wrote the files and propose_dashboard showed the draft. Your \
         earlier answers in this chat show only your words, without the files you wrote \
         then: write them in full again anyway. Always include one button with the \
         attribute `data-irori-ask`, drawn in the page's own style, to ask you for \
         changes.\n\n",
    );
    if let Some(now) = now {
        brief.push_str(now);
        brief.push('\n');
    }
    brief.push_str(home);
    brief.push('\n');
    brief.push_str(crate::server::DASHBOARD_GUIDE);
    brief
}

/// Marks the `propose_dashboard` call Irori makes for files written with no call after them.
const IRORI_MADE: &str = "irori_made";
/// Marks a `propose_dashboard` call of an answer that reached its length limit.
const CUT_OFF: &str = "cut_off";
/// Said in a dashboard's chat when the model in use cannot call tools.
const NO_TOOLS_FOR_DASHBOARD: &str = "This model cannot call tools, so it cannot draft a \
    dashboard. Choose a model that supports tool calling in Settings, under Assistant.";

/// How the model writes a flow.
const FLOW_GRAMMAR: &str = "\
To change it, call `read_flow`, then `propose_flow` with the whole flow as JSON. Keep this \
flow's id. Leave out layout, groups and enabled: the canvas keeps those. Never put a `code` \
in a call; a lock or an alarm code is refused. Nothing is saved until the person presses \
Save, and Discard puts the old flow back, so say what you changed and that they can throw \
it away.\n\
A node is one of: {\"type\":\"trigger\",\"trigger\":{...}}; \
{\"type\":\"gate\",\"condition\":{...}}; {\"type\":\"switch\",\"cases\":[...]}; \
{\"type\":\"call\",\"service\":\"light.turn_on\",\"entity\":\"light.hall\",\"data\":{\"brightness_pct\":60}}; \
{\"type\":\"set\",\"name\":\"level\",\"expr\":\"num('sensor.lux')\"}; \
{\"type\":\"delay\",\"for\":\"5s\"}; \
{\"type\":\"wait\",\"until\":{\"type\":\"state\",\"entity\":\"binary_sensor.motion\",\"is\":false,\"for\":\"2m\"},\"timeout\":\"10m\"}; \
{\"type\":\"join\",\"mode\":\"all\",\"timeout\":\"1m\"}; {\"type\":\"stop\"}.\n\
Wires are [\"from\", \"to\"] or [\"from:yes\", \"to\"]. A gate's ports are yes and no, a \
wait's are matched and timeout, a call's are out and error, and a switch's are case_1, \
case_2, and else. From without a port means out.\n\
A trigger is {\"type\":\"state\",\"entity\":\"binary_sensor.motion\",\"to\":true}, \
{\"type\":\"time\",\"at\":\"07:00\"}, {\"type\":\"sun\",\"event\":\"sunset\",\"offset\":\"-30m\"}, \
or {\"type\":\"startup\"}. A condition is {\"type\":\"expr\",\"expr\":\"num('sensor.lux') < 30\"} \
or {\"type\":\"state\",\"entity\":\"binary_sensor.motion\",\"is\":true}. A number in a call \
may be worked out: {\"brightness_pct\":{\"expr\":\"var('level')\"}}.\n";
/// How much of a log one `read_logs` hands back, newest lines kept.
const LOG_ANSWER: usize = 4_000;

/// One question at a time for the model on this machine. Ollama would queue a second one
/// anyway; holding it here lets the page say so, and keeps its wait off the clock.
static LOCAL_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What the Settings page and the sidebar need. The key itself is never in here.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub ready: bool,
    pub mode: Mode,
    pub model: Option<String>,
    pub detail: String,
    /// `"set"` or `"missing"`.
    pub credential: &'static str,
    pub local_tag: String,
    pub library: String,
    pub library_index: &'static str,
    pub ollama: &'static str,
    /// Whether the Ollama on this machine is the one Irori installed, and so can remove.
    pub managed: bool,
    pub pulled: Vec<Pulled>,
    pub preset: CloudPreset,
    pub base_url: String,
    pub cloud_model: String,
    /// Whether a cloud answer leaves the house.
    pub cloud: bool,
    /// Memory a model could be loaded into right now, and how much the machine has.
    pub memory_free: u64,
    pub memory_total: u64,
    /// The context a local model is asked to be loaded with, in tokens, and the bounds on it.
    pub local_context: u64,
    pub context_min: u64,
    pub context_max: u64,
    /// The context the model in use really has: what was asked for, or the most the model
    /// was made for when that is less.
    pub context: u64,
    /// What the person wants kept to in every conversation.
    pub instructions: String,
    pub instructions_max: usize,
    /// The person's own Claude Code, as a way to answer.
    pub subscription: SubscriptionStatus,
    /// The connections that are set up, which a chat chooses between.
    pub connections: Vec<Connection>,
}

/// One set-up way to answer.
#[derive(Debug, Clone, Serialize)]
pub struct Connection {
    pub id: Mode,
    pub ready: bool,
    /// Empty for anybody who is not an owner.
    pub model: String,
    /// Why it is not ready, for an owner.
    pub detail: String,
    /// Whether a question to it leaves the house.
    pub cloud: bool,
    /// The effort levels its model takes. Empty where it takes none, or Irori cannot know.
    pub efforts: Vec<String>,
}

/// What the chat that asks chose.
#[derive(Debug, Clone, Default)]
pub struct Choice {
    pub connection: Option<Mode>,
    pub effort: Option<String>,
}

/// What Settings shows of Claude Code on this machine.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SubscriptionStatus {
    /// `not_found`, `too_old`, `installed`, `not_signed_in`, `ready` or `broken`; empty where
    /// it is not the person's to see.
    pub state: &'static str,
    /// What is wrong, when `state` is `broken`.
    pub problem: String,
    pub version: Option<String>,
    pub min_version: String,
    /// The model asked of Claude Code. Empty is Claude Code's own choice.
    pub model: String,
    pub models: Vec<&'static str>,
    /// The command that signs Claude Code in, which the person runs in a terminal.
    pub login_command: String,
    /// What installing does, shown before it is done, and whether Irori can do it here.
    pub install_steps: Vec<String>,
    pub can_install: bool,
    /// Whether Irori's terminal can run a shell here: not on Windows.
    pub terminal: bool,
}

impl SubscriptionStatus {
    fn read(file: &AssistantFile, check: &claude::Check) -> Self {
        Self {
            state: check.health.word(),
            problem: match &check.health {
                claude::Health::Broken(problem) => problem.clone(),
                _ => String::new(),
            },
            version: check.version.clone(),
            min_version: claude::MIN_VERSION.map(|n| n.to_string()).join("."),
            model: file.subscription.model.clone(),
            models: claude::MODELS.to_vec(),
            login_command: claude::login_command(check.path.as_deref()),
            install_steps: claude::install_steps(),
            can_install: claude::can_install(),
            terminal: cfg!(unix),
        }
    }
}

impl Status {
    /// The connection a question with no choice goes to: the default, ready or not. Another
    /// one is never used in its place: that could send a question out of the house that the
    /// person meant to keep on this machine.
    fn answering(&self) -> Option<&Connection> {
        self.connections.iter().find(|one| one.id == self.mode)
    }

    /// What somebody who isn't an owner is told: whether they can ask, and whether what they
    /// ask leaves the house. How the model is set up, the machine it runs on and the standing
    /// instructions are the owner's.
    pub fn for_a_person(self) -> Status {
        let answering = self.answering().map(|one| (one.id, one.cloud, one.ready));
        let cloud = answering.map_or(self.cloud, |(_, cloud, _)| cloud);
        let mode = answering.map_or(self.mode, |(id, _, _)| id);
        // What is said is about the default, which a chat uses unless told otherwise.
        let default_ready = answering.is_some_and(|(_, _, ready)| ready);
        let detail = match (default_ready, cloud) {
            (false, _) if self.ready => "The default connection is not ready. Select a \
                different one in the chat, or ask an owner of the home to look at it."
                .to_owned(),
            (true, true) if mode == Mode::Subscription => "Claude gives the answers, through \
                Claude Code on this machine. Your question goes out of the house. The names and \
                states of the devices in your rooms and your automations go with it."
                .to_owned(),
            (true, true) => "Answers come from a model outside the house. What you ask leaves it, \
                with the names and states of the devices in your rooms and your own automations."
                .to_owned(),
            (true, false) => "Answers come from a model on this machine.".to_owned(),
            (false, _) => "The assistant is not set up yet. An owner of the home sets it up in \
                Settings."
                .to_owned(),
        };
        Status {
            ready: self.ready,
            mode: self.mode,
            model: None,
            detail,
            credential: "",
            local_tag: String::new(),
            library: String::new(),
            library_index: "",
            ollama: "",
            managed: false,
            pulled: Vec::new(),
            preset: self.preset,
            base_url: String::new(),
            cloud_model: String::new(),
            cloud: self.cloud,
            connections: self
                .connections
                .into_iter()
                .map(|one| Connection {
                    model: String::new(),
                    detail: String::new(),
                    ..one
                })
                .collect(),
            memory_free: 0,
            memory_total: 0,
            local_context: 0,
            context_min: 0,
            context_max: 0,
            context: self.context,
            instructions: String::new(),
            instructions_max: 0,
            subscription: SubscriptionStatus::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Pulled {
    pub name: String,
    pub size: u64,
    pub active: bool,
    /// Whether Ollama has it in memory now.
    pub loaded: bool,
    /// About how much memory it takes once loaded.
    pub needs: u64,
    /// The most context it was made for, when it says.
    pub context_most: Option<u64>,
}

#[derive(Debug)]
pub enum ChatEvent {
    Delta(String),
    /// The model has gone to look something up. The tool's name.
    Step(String),
    /// The model has drawn on the plan the person is editing. The whole plan as it now stands,
    /// for the page to take as its working copy. Nothing has been written anywhere.
    Plan(Box<Floorplan>),
    /// The model wants floors or rooms removed. It can't: the person is asked, on the page,
    /// and the page removes what they say yes to.
    Confirm(Vec<Removal>),
    /// The model has filled in the helper builder the person has open: `{kind, name,
    /// settings, entities}`, for the page to take into its form. Nothing has been made.
    Helper(Value),
    /// The model has suggested a new version of the automation open in the editor. The page
    /// shows it on the canvas. Nothing has been saved.
    Flow(Value),
    /// The model has written a draft of a dashboard: `{id, n}`, `n` counting the drafts of this
    /// answer, so the page shows each new one. Nothing has been saved.
    Dashboard(Value),
    /// The dashboard as the model is writing it, before its call has ended: `{files: [[path,
    /// text, open]], bytes}`, for the page to show taking shape. Unchecked and never kept.
    Building(Value),
    Error(String),
    Done,
}

/// A picture or a PDF given with a question, for the model to look at: a floorplan somebody
/// already has, to draw the home from. Held for the one answer and never kept — the transcript
/// only says that there was one.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Attachment {
    pub name: String,
    pub media_type: String,
    /// The file itself, in base64.
    pub data: String,
}

impl Attachment {
    /// The most a file may be, in base64 characters: about 8 MB of file.
    const MOST: usize = 11_000_000;

    const KINDS: [&'static str; 5] = [
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
        "application/pdf",
    ];

    fn is_pdf(&self) -> bool {
        self.media_type == "application/pdf"
    }

    /// Why this can't be handed to a model, if it can't.
    fn check(&self) -> Result<(), String> {
        if !Self::KINDS.contains(&self.media_type.as_str()) {
            return Err(
                "That file is not a picture or a PDF. A PNG, JPEG, WebP, GIF or PDF can be read."
                    .into(),
            );
        }
        if self.data.len() > Self::MOST {
            return Err("That file is too big. Up to about 8 MB can be read.".into());
        }
        let base64 = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=');
        if self.data.is_empty() || !self.data.chars().all(base64) {
            return Err("That file did not arrive whole. Try attaching it again.".into());
        }
        Ok(())
    }

    /// Its name as it is said back: short, and nothing but the name.
    fn said(&self) -> String {
        let name: String = self
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect();
        if name.trim().is_empty() {
            "a file".to_owned()
        } else {
            name
        }
    }
}

/// A floor or a room the model asked to have removed, for the person to say yes or no to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Removal {
    /// `floor` or `area`.
    pub kind: &'static str,
    pub id: String,
    pub name: String,
}

struct Env<'a> {
    core: &'a Core,
    config: &'a Config,
    history: &'a History,
    db: &'a Path,
    log: &'a syslog::Log,
    /// Whether whoever is asking may change how the home is set up.
    owner: bool,
    /// Who is asking, when somebody signed in is.
    user: Option<irori_types::UserId>,
    /// What they have of the home: everything the model is told, and everything a tool finds,
    /// is only this (`docs/specs/access.md` §2).
    reach: irori_core::Reach,
}

impl Env<'_> {
    fn devices(&self) -> Vec<irori_types::Device> {
        self.core.seen(&self.reach).devices()
    }

    fn entities(&self) -> Vec<irori_types::Entity> {
        self.core.seen(&self.reach).entities()
    }

    fn states(&self) -> Vec<EntityState> {
        self.core.seen(&self.reach).states()
    }

    fn areas(&self) -> Vec<irori_types::Area> {
        self.core.seen(&self.reach).areas()
    }

    fn floors(&self) -> Vec<irori_types::Floor> {
        self.core.seen(&self.reach).floors()
    }

    fn floorplan(&self) -> Floorplan {
        self.core.seen(&self.reach).floorplan()
    }

    /// Where this person's conversation in `scope` is kept: owners share theirs, and anybody
    /// else has their own.
    fn memory(&self, scope: &str) -> String {
        remembered_in(scope, !self.owner, self.user.as_ref())
    }

    /// Who the Automations extension is told is asking: the flows it shows are the asker's.
    fn caller(&self) -> irori_protocol::engine::Caller {
        if self.owner {
            irori_protocol::engine::Caller::owner()
        } else {
            irori_protocol::engine::Caller {
                user: self.user.clone(),
                owner: false,
            }
        }
    }
}

async fn status(env: &Env<'_>, data_dir: &Path) -> Status {
    let file = load_file(&env.config.dir().await);
    let has_key = env.config.assistant_key().await.is_some();
    let (ollama_up, pulled) = match tags().await {
        Ok(models) => (true, models),
        Err(_) => (false, Vec::new()),
    };
    let host = crate::host_info::read(data_dir);
    let memory_free = host.memory_free();
    let in_memory = if ollama_up {
        loaded().await
    } else {
        Vec::new()
    };
    let mut models = Vec::new();
    let mut local_efforts = Vec::new();
    for model in pulled {
        let described = described(&model).await;
        let needs = irori_assist::local_needs(
            model.size,
            described.shape,
            local_context(file.local.context, described.context_most),
        );
        if model.name == file.local.tag {
            local_efforts = described.efforts.clone();
        }
        models.push(Pulled {
            active: model.name == file.local.tag,
            loaded: in_memory.contains(&model.name),
            name: model.name,
            size: model.size,
            needs,
            context_most: described.context_most,
        });
    }
    let pulled = models;
    let active = pulled.iter().find(|model| model.active);
    let context = local_context(
        file.local.context,
        active.and_then(|model| model.context_most),
    );
    let fits = active
        .map(|model| irori_assist::local_fits(model.needs, memory_free, model.loaded))
        .unwrap_or(false);
    // A local model is ready when it is in memory. Downloaded is not enough: the first
    // question would otherwise wait on a load that may not fit, or take minutes.
    let is_loaded = active.is_some_and(|model| model.loaded);
    let local_ready = file.offers(Mode::Local) && ollama_up && is_loaded;
    let cloud = cloud_ready(&file, has_key);
    // Only where Claude Code is set up is its login looked at on every reading: the Settings
    // card asks for it by itself when it is opened.
    let claude = claude::inspect(file.offers(Mode::Subscription)).await;
    let claude_ready = file.offers(Mode::Subscription) && claude.health == claude::Health::Ready;
    let mut connections = Vec::new();
    for &id in &file.connections {
        if file.mode == Mode::Off {
            break;
        }
        let (ready, model, efforts) = match id {
            Mode::Local => (local_ready, file.local.tag.clone(), local_efforts.clone()),
            Mode::Cloud => (
                cloud,
                file.cloud.model.clone(),
                cloud_efforts(&file, env.config, cloud).await,
            ),
            Mode::Subscription => (
                claude_ready,
                file.subscription.model.clone(),
                irori_assist::EFFORTS.map(str::to_owned).to_vec(),
            ),
            Mode::Off => continue,
        };
        let detail = if ready {
            String::new()
        } else {
            match id {
                Mode::Off => String::new(),
                Mode::Subscription => match &claude.health {
                    claude::Health::NotFound => {
                        "Irori cannot find Claude Code on this machine.".to_owned()
                    }
                    claude::Health::TooOld => format!(
                        "Claude Code {} is older than version {}. Run `claude update`.",
                        claude.version.as_deref().unwrap_or("?"),
                        claude::MIN_VERSION.map(|n| n.to_string()).join(".")
                    ),
                    claude::Health::NotSignedIn => format!(
                        "Claude Code is not signed in. Run `{}` in a terminal.",
                        claude::LOGIN_COMMAND
                    ),
                    claude::Health::Broken(problem) => problem.clone(),
                    claude::Health::Installed | claude::Health::Ready => {
                        "Claude Code is not ready.".to_owned()
                    }
                },
                Mode::Local if !ollama_up => format!(
                    "Ollama is not running on this machine yet. Install and download puts it here along with {DEFAULT_TAG}."
                ),
                Mode::Local if active.is_none() => {
                    format!("Download {} to this machine.", file.local.tag)
                }
                Mode::Local if fits => format!(
                    "{} is downloaded but not loaded. Load it to use it.",
                    file.local.tag
                ),
                Mode::Local => {
                    let needs = active.map(|model| model.needs).unwrap_or(0);
                    format!(
                        "{} takes about {} of memory once loaded, and {} is free. Free some, or use a smaller model.",
                        file.local.tag,
                        bytes(needs),
                        bytes(memory_free)
                    )
                }
                Mode::Cloud if !has_key => "A cloud model needs its key.".to_owned(),
                Mode::Cloud if file.cloud.model.is_empty() => "Name the cloud model.".to_owned(),
                Mode::Cloud => "A cloud model needs an endpoint.".to_owned(),
            }
        };
        connections.push(Connection {
            id,
            ready,
            model,
            detail,
            cloud: id != Mode::Local,
            efforts,
        });
    }
    let ready = connections.iter().any(|one| one.ready);
    // What is said at the top is about the default, or else about one that works.
    let shown = connections
        .iter()
        .find(|one| one.id == file.mode && one.ready)
        .or_else(|| connections.iter().find(|one| one.ready))
        .map_or(file.mode, |one| one.id);
    let detail = if ready {
        match shown {
            Mode::Local => format!("{} is running on this machine.", file.local.tag),
            Mode::Cloud => format!(
                "Answers come from {} at {}. What you ask leaves the house, and with it device names and states, your automations, the floorplan, Irori's settings and lines of its log.",
                file.cloud.model, file.cloud.base_url
            ),
            Mode::Subscription => format!(
                "Claude gives the answers, through Claude Code on this machine{}. Your question \
                 goes out of the house. Device names and states, automations, the floorplan, \
                 Irori settings and log lines go with it. The Anthropic terms apply to your \
                 subscription.",
                if file.subscription.model.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", file.subscription.model)
                }
            ),
            Mode::Off => String::new(),
        }
    } else {
        connections
            .iter()
            .find(|one| one.id == file.mode)
            .map_or_else(
                || "Select a local model, a cloud API or your Claude subscription.".to_owned(),
                |one| one.detail.clone(),
            )
    };
    let model = connections
        .iter()
        .find(|one| one.id == shown && one.ready)
        .map(|one| match one.id {
            Mode::Subscription if one.model.is_empty() => "Claude".to_owned(),
            Mode::Subscription => format!("Claude {}", one.model),
            _ => one.model.clone(),
        });
    let subscription = SubscriptionStatus::read(&file, &claude);
    Status {
        ready,
        mode: file.mode,
        model,
        detail,
        credential: if has_key { "set" } else { "missing" },
        library: library_page(&file.local.tag),
        local_tag: file.local.tag.clone(),
        library_index: "https://ollama.com/library",
        ollama: if ollama_up { "up" } else { "down" },
        managed: ollama::installed(data_dir),
        pulled,
        memory_free,
        memory_total: host.memory_total,
        preset: file.cloud.preset,
        base_url: file.cloud.base_url,
        cloud_model: file.cloud.model,
        cloud: matches!(shown, Mode::Cloud | Mode::Subscription),
        subscription,
        connections,
        local_context: file.local.context,
        context_min: irori_assist::CONTEXT_MIN,
        context_max: irori_assist::CONTEXT_MAX,
        context,
        instructions: file.instructions,
        instructions_max: irori_assist::INSTRUCTIONS_MAX,
    }
}

pub async fn save(
    config: &Config,
    core: &Core,
    data_dir: &Path,
    body: &Value,
) -> Result<AssistantFile, String> {
    let mut file = load_file(&config.dir().await);
    let before = (
        file.offers(Mode::Local),
        file.local.tag.clone(),
        file.local.context,
    );
    if let Some(mode) = body.get("mode").and_then(|value| value.as_str()) {
        file.mode = match mode {
            "off" => Mode::Off,
            "local" => Mode::Local,
            "cloud" => Mode::Cloud,
            "subscription" => Mode::Subscription,
            _ => return Err("mode is off, local, cloud, or subscription".to_owned()),
        };
    }
    if let Some(remove) = body.get("remove").and_then(|value| value.as_str()) {
        file.remove(match remove {
            "local" => Mode::Local,
            "cloud" => Mode::Cloud,
            "subscription" => Mode::Subscription,
            _ => return Err("remove is local, cloud, or subscription".to_owned()),
        });
    }
    if let Some(tag) = body.get("local_tag").and_then(|value| value.as_str()) {
        file.local.tag = tag.to_owned();
    }
    if let Some(preset) = body.get("preset").and_then(|value| value.as_str()) {
        file.cloud.preset = preset_named(preset)
            .ok_or_else(|| "preset is openai, anthropic, grok, or compatible".to_owned())?;
        if body
            .get("base_url")
            .and_then(|value| value.as_str())
            .is_none()
        {
            file.cloud.base_url = file.cloud.preset.default_base_url().to_owned();
        }
    }
    if let Some(url) = body.get("base_url").and_then(|value| value.as_str()) {
        file.cloud.base_url = url.to_owned();
    }
    if let Some(model) = body.get("model").and_then(|value| value.as_str()) {
        file.cloud.model = model.to_owned();
    }
    if let Some(model) = body
        .get("subscription_model")
        .and_then(|value| value.as_str())
    {
        file.subscription.model = model.to_owned();
    }
    if let Some(text) = body.get("instructions").and_then(|value| value.as_str()) {
        file.instructions = text.to_owned();
    }
    if let Some(context) = body.get("context") {
        file.local.context = context
            .as_u64()
            .ok_or_else(|| "context is a number of tokens".to_owned())?;
    }
    let file = file.validated()?;
    // A model in memory was loaded with the context it was asked for then. A new one means
    // loading it again, so whether it would still fit is settled before anything is written.
    let resized = file.offers(Mode::Local)
        && before.0
        && file.local.tag == before.1
        && file.local.context != before.2
        && loaded().await.contains(&file.local.tag);
    if resized {
        room_for(data_dir, &file.local.tag, before.2, file.local.context).await?;
    }
    write_file(&config.dir().await, &file)?;
    claude::forget();
    // A model that stops being set up gives its memory back now: two of them don't fit on a
    // small machine.
    if before.0
        && (!file.offers(Mode::Local) || file.local.tag != before.1)
        && loaded().await.contains(&before.1)
    {
        let _ = hold(data_dir, &before.1, false, before.2).await;
    }
    if let Some(key) = body.get("api_key").and_then(|value| value.as_str()) {
        set_key(config, core, key).await?;
    }
    // Choosing a downloaded model is asking to use it, so it is loaded. If it won't fit, the
    // card says it is not loaded, and Load says why.
    if file.offers(Mode::Local) && (!before.0 || file.local.tag != before.1) {
        let _ = hold(data_dir, &file.local.tag, true, file.local.context).await;
    }
    if resized {
        hold(data_dir, &file.local.tag, false, before.2).await?;
        if let Err(error) = hold(data_dir, &file.local.tag, true, file.local.context).await {
            // It didn't fit after all. The context goes back to what it was, and so does the
            // model, so the assistant is left as it was found and not without a model.
            let mut back = file.clone();
            back.local.context = before.2;
            write_file(&config.dir().await, &back)?;
            let _ = hold(data_dir, &back.local.tag, true, before.2).await;
            return Err(error);
        }
    }
    Ok(file)
}

/// Whether `tag`, in memory with room for `had` tokens, could be loaded again with room for
/// `asked`: the memory it holds now counts as free, since it is let go first.
async fn room_for(data_dir: &Path, tag: &str, had: u64, asked: u64) -> Result<(), String> {
    let models = tags()
        .await
        .map_err(|()| "Ollama is not running on this machine.".to_owned())?;
    let Some(model) = models.iter().find(|model| model.name == tag) else {
        return Ok(());
    };
    let described = described(model).await;
    let needs = |context: u64| {
        irori_assist::local_needs(
            model.size,
            described.shape,
            local_context(context, described.context_most),
        )
    };
    let free = crate::host_info::read(data_dir)
        .memory_free()
        .saturating_add(needs(had));
    if irori_assist::local_fits(needs(asked), free, false) {
        Ok(())
    } else {
        Err(format!(
            "With room for {} tokens, {tag} takes about {} of memory, and {} would be free.",
            local_context(asked, described.context_most),
            bytes(needs(asked)),
            bytes(free)
        ))
    }
}

/// Where the conversation `scope` is kept for somebody: the one the owners share, or, for
/// anybody who is not an owner (`own`), theirs alone. What the model says to an owner is drawn
/// from Settings and the logs, and what it says to a person with some rooms from those rooms, so
/// neither is for anybody else to read, clear or stop. `scope` is checked by [`check_scope`]
/// first; a scope with a `#` in it never passes, so a key can't be asked for by its name.
pub fn remembered_in(scope: &str, own: bool, user: Option<&irori_types::UserId>) -> String {
    if own {
        format!("{scope}#{}", user.map_or("", |user| user.as_str()))
    } else {
        scope.to_owned()
    }
}

/// The scope a key from [`remembered_in`] is a conversation of.
fn scope_of(key: &str) -> &str {
    key.split_once('#').map_or(key, |(scope, _)| scope)
}

/// Forgets every conversation a person had, and what is known of what they could reach.
pub fn forget_conversations_of(db: &Path, user: &irori_types::UserId) -> Result<(), String> {
    let conn = open_db(db)?;
    conn.execute(
        "DELETE FROM assistant_reach WHERE user = ?1",
        [user.as_str()],
    )
    .map_err(|error| error.to_string())?;
    let suffix = format!("#{user}");
    for table in ["assistant_message", "assistant_usage"] {
        conn.execute(
            &format!("DELETE FROM {table} WHERE substr(scope, -length(?1)) = ?1"),
            [&suffix],
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Keeps a person's chats only while everything they were told in them is still theirs. What
/// they could reach (rooms, floors, devices and entities) is written down with the chats; when
/// anything of it is gone (a room taken away, a device moved out, the whole home become some of
/// it) the chats go, whichever way that happened, and this says `true`. A person who only gains
/// reach keeps theirs: what was said is still within it.
pub fn keep_to_reach(
    db: &Path,
    user: &irori_types::UserId,
    reach: &irori_core::Reach,
) -> Result<bool, String> {
    let now: Option<std::collections::BTreeSet<String>> =
        reach.marks().map(|marks| marks.into_iter().collect());
    let current = match &now {
        None => "*".to_owned(),
        Some(marks) => marks.iter().cloned().collect::<Vec<_>>().join("\n"),
    };
    use rusqlite::OptionalExtension as _;
    let conn = open_db(db)?;
    let before: Option<String> = conn
        .query_row(
            "SELECT entities FROM assistant_reach WHERE user = ?1",
            [user.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    if before.as_deref() == Some(current.as_str()) {
        return Ok(false);
    }
    let lost = match (&before, &now) {
        // Nothing is known of what they could reach, so nothing can be said to be theirs still.
        (None, _) => true,
        (Some(_), None) => false,
        (Some(before), Some(now)) => {
            before == "*"
                || before
                    .split('\n')
                    .any(|mark| !mark.is_empty() && !now.contains(mark))
        }
    };
    if lost {
        forget_conversations_of(db, user)?;
    }
    conn.execute(
        "INSERT INTO assistant_reach (user, entities) VALUES (?1, ?2)
         ON CONFLICT (user) DO UPDATE SET entities = excluded.entities",
        [user.as_str(), current.as_str()],
    )
    .map_err(|error| error.to_string())?;
    Ok(lost)
}

/// What a person has of the home as it is now, not as it was when they asked.
async fn reach_now(env: &Env<'_>, user: &irori_types::UserId) -> irori_core::Reach {
    match env.config.people().await.user(user) {
        Some(person) if person.role.runs_the_home() => irori_core::Reach::Whole,
        Some(person) => env.core.reach_for(person.areas.as_deref()),
        None => irori_core::Reach::nothing(),
    }
}

/// What was said in the conversation kept as `key` (see [`remembered_in`]), and how much of
/// the model's context its last answer took.
pub fn transcript(db: &Path, key: &str) -> Result<(Vec<Remembered>, Option<Usage>), String> {
    check_scope(scope_of(key))?;
    let turns = load_turns(db, key)?;
    // A conversation with nothing left in it takes nothing.
    let used = if turns.is_empty() {
        None
    } else {
        load_usage(db, key)?
    };
    Ok((turns, used))
}

/// Clears one conversation for everybody who had it: a new dashboard that takes the id of
/// one that was discarded starts with an empty chat.
pub fn clear_for_all(db: &Path, scope: &str) -> Result<(), String> {
    check_scope(scope)?;
    let conn = open_db(db)?;
    let mine = format!("{scope}#");
    for table in ["assistant_message", "assistant_usage"] {
        conn.execute(
            &format!("DELETE FROM {table} WHERE scope = ?1 OR substr(scope, 1, length(?2)) = ?2"),
            [scope, mine.as_str()],
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub fn clear(db: &Path, key: &str) -> Result<(), String> {
    check_scope(scope_of(key))?;
    let conn = open_db(db)?;
    conn.execute("DELETE FROM assistant_message WHERE scope = ?1", [key])
        .map_err(|error| error.to_string())?;
    conn.execute("DELETE FROM assistant_usage WHERE scope = ?1", [key])
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Makes sure an Ollama is answering: Irori's own is installed if none is on the machine,
/// and started if it isn't running. Progress and failure go to `tx`.
async fn ready_ollama(data_dir: &Path, tx: &mpsc::Sender<ChatEvent>) -> bool {
    if ollama::listening().await {
        return true;
    }
    {
        if !ollama::installed(data_dir) {
            let free = crate::host_info::read(data_dir).disk.available;
            let mut last = 0u64;
            let mut report = |done: u64, total: u64| {
                // A line every couple of megabytes is plenty for a progress bar.
                if done - last >= 2 * 1024 * 1024 || done == total {
                    last = done;
                    let line = json!({
                        "status": "installing Ollama",
                        "completed": done,
                        "total": total,
                    });
                    let _ = tx.try_send(ChatEvent::Delta(line.to_string()));
                }
                !tx.is_closed()
            };
            if let Err(error) = ollama::install(data_dir, free, &mut report).await {
                let _ = tx.send(ChatEvent::Error(error)).await;
                return false;
            }
        }
        let line = json!({ "status": "starting Ollama" });
        let _ = tx.send(ChatEvent::Delta(line.to_string())).await;
        match ollama::start(data_dir).await {
            Ok(true) => true,
            Ok(false) => {
                let _ = tx
                    .send(ChatEvent::Error(
                        "Ollama is not running on this machine, so there is nowhere to download the model."
                            .into(),
                    ))
                    .await;
                false
            }
            Err(error) => {
                let _ = tx.send(ChatEvent::Error(error)).await;
                false
            }
        }
    }
}

/// Installs and starts Irori's own Ollama, without downloading a model.
pub async fn install(data_dir: &Path, tx: mpsc::Sender<ChatEvent>) {
    if ready_ollama(data_dir, &tx).await {
        let _ = tx.send(ChatEvent::Done).await;
    }
}

/// Pulls `tag` through the local Ollama and remembers it as the on-device model. With no
/// Ollama on the machine, Irori's own is installed and started first.
pub async fn pull(config: &Config, data_dir: &Path, tag: &str, tx: mpsc::Sender<ChatEvent>) {
    let tag = model_tag(tag);
    let tag = tag.as_str();
    if tag.is_empty() {
        let _ = tx
            .send(ChatEvent::Error("Name the model to download.".into()))
            .await;
        return;
    }
    if !ready_ollama(data_dir, &tx).await {
        return;
    }
    let client = client();
    let request = client
        .post(format!("{OLLAMA}/api/pull"))
        .json(&json!({ "model": tag, "stream": true }))
        .send();
    let response = match waited(&tx, QUIET, request).await {
        Ok(Ok(response)) if response.status().is_success() => response,
        Ok(Ok(response)) => {
            let _ = tx
                .send(ChatEvent::Error(format!(
                    "Ollama refused the download ({}).",
                    response.status()
                )))
                .await;
            return;
        }
        Err(error) if error == CLIENT_LEFT => return,
        Ok(Err(_)) | Err(_) => {
            let _ = tx
                .send(ChatEvent::Error(
                    "Ollama is not running on this machine, so there is nowhere to download the model."
                        .into(),
                ))
                .await;
            return;
        }
    };
    let mut stream = response.bytes_stream();
    let mut lines = Lines::default();
    let mut failed = false;
    loop {
        let chunk = match waited(&tx, QUIET, stream.next()).await {
            Ok(Some(Ok(chunk))) => chunk,
            Ok(None) => break,
            Err(error) if error == CLIENT_LEFT => return,
            Ok(Some(Err(_))) | Err(_) => {
                failed = true;
                break;
            }
        };
        for line in lines.push(&chunk) {
            if line.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if let Some(error) = value.get("error").and_then(|error| error.as_str()) {
                let _ = tx.send(ChatEvent::Error(error.to_owned())).await;
                return;
            }
            if tx.send(ChatEvent::Delta(value.to_string())).await.is_err() {
                return;
            }
        }
    }
    if failed {
        let _ = tx
            .send(ChatEvent::Error("The download stopped early.".into()))
            .await;
        return;
    }
    let mut file = load_file(&config.dir().await);
    file.mode = Mode::Local;
    file.local.tag = tag.to_owned();
    let context = file.local.context;
    if let Ok(file) = file.validated() {
        let _ = write_file(&config.dir().await, &file);
    }
    // Downloaded and chosen, it is loaded too, so it is ready when the bar finishes.
    let line = json!({ "status": "loading the model" });
    let _ = tx.send(ChatEvent::Delta(line.to_string())).await;
    if let Err(error) = hold(data_dir, tag, true, context).await {
        let _ = tx.send(ChatEvent::Error(error)).await;
        return;
    }
    let _ = tx.send(ChatEvent::Done).await;
}

/// Brings the local model back after a start: Irori's Ollama, then the model in use, when
/// that is how the assistant is set. Nothing waits on it.
pub async fn wake(config: &Config, data_dir: &Path) {
    match ollama::start(data_dir).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            tracing::warn!(%error, "the local model's Ollama did not start");
            return;
        }
    }
    let file = load_file(&config.dir().await);
    if file.offers(Mode::Local)
        && let Err(error) = hold(data_dir, &file.local.tag, true, file.local.context).await
    {
        tracing::warn!(tag = %file.local.tag, %error, "the local model was not loaded");
    }
}

/// Loads a downloaded model into memory ahead of the first question, with room for `context`
/// tokens (or as many as the model was made for, when that is fewer), or lets it go.
pub async fn hold(data_dir: &Path, tag: &str, load: bool, context: u64) -> Result<(), String> {
    let tag = model_tag(tag);
    let free_before = crate::host_info::read(data_dir).memory_free();
    let mut context = context;
    if load {
        let models = tags()
            .await
            .map_err(|()| "Ollama is not running on this machine.".to_owned())?;
        let model = models
            .iter()
            .find(|model| model.name == tag)
            .ok_or_else(|| format!("{tag} has not been downloaded."))?;
        let described = described(model).await;
        context = local_context(context, described.context_most);
        let needs = irori_assist::local_needs(model.size, described.shape, context);
        let free = crate::host_info::read(data_dir).memory_free();
        let already = loaded().await.contains(&tag);
        if !irori_assist::local_fits(needs, free, already) {
            return Err(format!(
                "{tag} takes about {} of memory once loaded, and {} is free.",
                bytes(needs),
                bytes(free)
            ));
        }
    }
    let mut body =
        json!({ "model": tag, "keep_alive": if load { json!(KEEP_LOADED) } else { json!(0) } });
    if load {
        body["options"] = json!({ "num_ctx": context });
    }
    let response = client()
        .post(format!("{OLLAMA}/api/generate"))
        .timeout(QUIET)
        .json(&body)
        .send()
        .await
        .map_err(|_| "Ollama is not running on this machine.".to_owned())?;
    if response.status().is_success() {
        // Ollama answers before it has finished letting go, and the status read next must
        // not catch the model half out.
        for _ in 0..40 {
            if loaded().await.contains(&tag) == load {
                if !load {
                    given_back(data_dir, free_before).await;
                }
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        return Err(if load {
            format!("{tag} was asked to load and is not in memory.")
        } else {
            format!("{tag} was asked to unload and is still in memory.")
        });
    }
    let status = response.status();
    let said = response.text().await.unwrap_or_default();
    tracing::warn!(%tag, %status, said = %scrub(&said, ""), "the local model would not load");
    Err(explained(&format!("the model refused ({status}): {said}")))
}

/// Waits, briefly, for the memory an unloaded model held to show up as free. The system
/// takes a moment to count it, and a reading taken before then says there is no room for the
/// model that just left.
async fn given_back(data_dir: &Path, free_before: u64) {
    for _ in 0..12 {
        let free = crate::host_info::read(data_dir).memory_free();
        if free >= free_before.saturating_add(256 * 1024 * 1024) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Loads a downloaded model and sets it up for chats. It becomes the default only when it
/// was not set up before. Any other model in memory is let go first, so the room it held counts.
pub async fn choose(config: &Config, data_dir: &Path, tag: &str) -> Result<(), String> {
    let tag = model_tag(tag);
    let dir = config.dir().await;
    let context = load_file(&dir).local.context;
    for other in loaded().await {
        if other != tag {
            let _ = hold(data_dir, &other, false, context).await;
        }
    }
    hold(data_dir, &tag, true, context).await?;
    // Read again: loading takes a while, and something else may have been saved meanwhile.
    let mut file = load_file(&dir);
    file.take_up(Mode::Local);
    file.local.tag = tag;
    write_file(&dir, &file.validated()?)
}

/// Deletes a downloaded model. The one in use going turns the assistant off.
pub async fn forget(config: &Config, tag: &str) -> Result<(), String> {
    let tag = model_tag(tag);
    let response = client()
        .delete(format!("{OLLAMA}/api/delete"))
        .timeout(Duration::from_secs(30))
        .json(&json!({ "model": tag }))
        .send()
        .await
        .map_err(|_| "Ollama is not running on this machine.".to_owned())?;
    if !response.status().is_success() && response.status() != reqwest::StatusCode::NOT_FOUND {
        return Err(format!(
            "Ollama refused to delete it ({}).",
            response.status()
        ));
    }
    let dir = config.dir().await;
    let mut file = load_file(&dir);
    if file.connections.contains(&Mode::Local) && file.local.tag == tag {
        file.remove(Mode::Local);
        write_file(&dir, &file)?;
    }
    Ok(())
}

/// Removes the Ollama Irori installed, and every model it downloaded.
pub async fn uninstall(config: &Config, data_dir: &Path) -> Result<(), String> {
    if !ollama::installed(data_dir) {
        return Err("This Ollama was not installed by Irori, so it is yours to remove.".to_owned());
    }
    ollama::uninstall(data_dir).await?;
    let dir = config.dir().await;
    let mut file = load_file(&dir);
    if file.connections.contains(&Mode::Local) {
        file.remove(Mode::Local);
        write_file(&dir, &file)?;
    }
    Ok(())
}

async fn answer(
    env: Env<'_>,
    scope: String,
    message: String,
    plan: Option<Floorplan>,
    attachment: Option<Attachment>,
    choice: Choice,
    tx: mpsc::Sender<ChatEvent>,
) {
    if let Err(error) = check_scope(&scope) {
        let _ = tx.send(ChatEvent::Error(error)).await;
        return;
    }
    // A picture is for drawing a floor from, so it is taken where a floor can be drawn, by
    // somebody who may draw one.
    let refused = match &attachment {
        Some(_) if !env.owner => {
            Some("Only an owner of the home can draw its floors from a picture.".to_owned())
        }
        Some(_) if floor_of(&scope).is_none() => {
            Some("A picture can be given on the Floorplan page, to draw from.".to_owned())
        }
        Some(attachment) => attachment.check().err(),
        None => None,
    };
    if let Some(error) = refused {
        let _ = tx.send(ChatEvent::Error(error)).await;
        return;
    }
    // The plan the person is in the middle of editing, when they asked from the Floorplan page
    // with it open. It is the page's working copy and stays the page's: the model draws on
    // this copy of it, and what it drew goes back to the page to keep or undo. A plan sent to
    // any other conversation is nobody's business, and one that couldn't be saved as it stands
    // is no ground to draw on.
    let plan = plan.filter(|_| floor_of(&scope).is_some() && env.owner);
    // Why the plan sent can't be drawn on, when it can't: said to the model, so that it says
    // so, and doesn't tell somebody who is already editing to go and press Edit.
    let unsound = plan
        .as_ref()
        .and_then(|plan| plan.check().err())
        .map(|why| why.to_string());
    let mut drawing = plan.filter(|_| unsound.is_none());
    let message = message.trim().to_owned();
    if message.is_empty() {
        let _ = tx
            .send(ChatEvent::Error("Write something to ask.".into()))
            .await;
        return;
    }
    if message.len() > 8_000 {
        let _ = tx
            .send(ChatEvent::Error("That message is too long.".into()))
            .await;
        return;
    }
    let file = load_file(&env.config.dir().await);
    let key = env.config.assistant_key().await.unwrap_or_default();
    let data_dir = env.db.parent().unwrap_or(env.db);
    let mut picture = status(&env, data_dir).await;
    // Why a connection is not ready names the model, the machine's memory or the Claude Code
    // version: an owner's to know. Somebody else is told only what they can do about it.
    let why_not = |detail: &str| {
        if env.owner {
            detail.to_owned()
        } else {
            "That connection is not ready. Select a different one, or ask an owner of the home \
             to look at the assistant in Settings."
                .to_owned()
        }
    };
    if !picture.ready {
        let detail = if env.owner {
            picture.detail
        } else {
            "The assistant is not ready. An owner of the home sets it up in Settings.".to_owned()
        };
        let _ = tx.send(ChatEvent::Error(detail)).await;
        return;
    }
    let chosen = match choice.connection {
        Some(id) => picture.connections.iter().find(|one| one.id == id),
        None => picture.answering(),
    };
    let Some(chosen) = chosen else {
        let _ = tx
            .send(ChatEvent::Error(
                "That connection is not set up. Select a different one.".into(),
            ))
            .await;
        return;
    };
    if !chosen.ready {
        let _ = tx.send(ChatEvent::Error(why_not(&chosen.detail))).await;
        return;
    }
    let effort = choice.effort.filter(|effort| !effort.is_empty());
    // Right after a start, Irori may not have heard Anthropic's levels yet, so it asks now
    // rather than refuse an effort that the browser kept from before.
    let mut efforts = chosen.efforts.clone();
    if effort.is_some()
        && efforts.is_empty()
        && chosen.id == Mode::Cloud
        && file.cloud.preset.is_anthropic()
    {
        efforts = cloud_efforts_now(&file, env.config).await;
    }
    if let Some(effort) = &effort
        && !efforts.contains(effort)
    {
        let _ = tx
            .send(ChatEvent::Error(
                "This model does not have that effort level. Select a different one.".into(),
            ))
            .await;
        return;
    }
    let answering = chosen.id;
    // What the model is told about "who answers" is this connection, not the default.
    if answering != picture.mode {
        picture.mode = answering;
        picture.detail = String::new();
    }
    let provider = match provider_for(&file, answering, &key, picture.context, effort, data_dir) {
        Ok(provider) => provider,
        Err(error) => {
            let _ = tx.send(ChatEvent::Error(error)).await;
            return;
        }
    };
    let system =
        match system_prompt(&env, &scope, &picture, drawing.as_ref(), unsound.as_deref()).await {
            Ok(system) => system,
            Err(error) => {
                let _ = tx.send(ChatEvent::Error(error)).await;
                return;
            }
        };
    let memory = env.memory(&scope);
    if !env.owner
        && let Some(user) = &env.user
        && let Err(error) = keep_to_reach(env.db, user, &env.reach).map(drop)
    {
        let _ = tx.send(ChatEvent::Error(error)).await;
        return;
    }
    let turns = match load_turns(env.db, &memory) {
        Ok(turns) => turns,
        Err(error) => {
            let _ = tx.send(ChatEvent::Error(error)).await;
            return;
        }
    };
    let earlier = &turns[..];
    if matches!(provider, Provider::Claude(_)) && attachment.is_some() {
        let _ = tx
            .send(ChatEvent::Error(
                "Irori sends only text to Claude Code, so it cannot read a picture or a PDF. To draw a \
                 floor from a file, select a cloud model or a local model in Settings."
                    .into(),
            ))
            .await;
        return;
    }
    // Ollama takes pictures but not a PDF.
    if provider.local() && attachment.as_ref().is_some_and(Attachment::is_pdf) {
        let _ = tx
            .send(ChatEvent::Error(
                "A model on this machine cannot read a PDF. Attach a picture of the plan, or \
                 choose a cloud model in Settings."
                    .into(),
            ))
            .await;
        return;
    }
    let system = if attachment.is_some() {
        format!(
            "{system}The person attached a floorplan, as a picture or a PDF. To draw the home \
             from it: read off each room and its measurements; where it gives none, assume \
             ordinary sizes from the proportions and say what you assumed. Work in whole \
             centimetres, start at [0,0] unless there is already a drawing to sit beside, keep \
             walls square to each other where the picture's are, make walls that meet share \
             their corner exactly, and put doors and windows where it shows them. Where it \
             shows rooms the home does not have yet, make them first with `edit_home`, then \
             trace each by the id you are given back.\n"
        )
    } else {
        system
    };
    let mut conversation = Conversation::from_turns(&system, earlier, &message);
    // What is remembered of a question with a file is that there was one.
    let message = match &attachment {
        Some(attachment) => format!("{message}\n\n(attached: {})", attachment.said()),
        None => message,
    };
    if let Some(attachment) = attachment
        && let Some(Item::User(text)) = conversation.items.pop()
    {
        conversation.items.push(Item::Shown(text, attachment));
    }
    let _turn = if provider.local() {
        match LOCAL_TURN.try_lock() {
            Ok(turn) => Some(turn),
            Err(_) => {
                let _ = tx.send(ChatEvent::Step("queued".into())).await;
                tokio::select! {
                    _ = tx.closed() => return,
                    turn = LOCAL_TURN.lock() => Some(turn),
                }
            }
        }
    } else {
        None
    };
    let mut rounds = 0u8;
    // How many floors and rooms this one question has had added, across every go at it.
    let mut added = 0usize;
    // Every model is offered the tools; one that turns them down is asked again without them.
    let mut tools_work = true;
    // Writing a dashboard, a reasoning model is asked to think less: at its usual effort Grok
    // thinks for many minutes before it writes the first line, and the page is written as
    // well with less. A model that refuses the setting is asked again without it.
    let mut think_less = writes_dashboard(&scope);
    // Everything the page was sent, so what is remembered is what was read.
    let mut text = String::new();
    // How much of its context the model had used by the end of its last round.
    let mut used = None;
    // The files of the last dashboard the model wrote, so a call that only puts its
    // dashboard.toml right needs not write the whole page again.
    let mut last_files: Option<Value> = None;
    // Whether this answer drafted the dashboard, and if not, why its last try was refused: an
    // answer that ends with neither says so, rather than ending as if it had.
    let mut drafted_once = false;
    let mut refused: Option<String> = None;
    // A model that gives up after a refusal is told once, firmly, to write the page.
    let mut pressed = false;
    loop {
        if tx.is_closed() {
            return;
        }
        // Drawing a floor, filling in a helper, or writing a flow or a dashboard takes more goes than
        // looking something up: a batch that was refused is worth another try.
        let authoring = floor_of(&scope).is_some()
            || scope == "helpers"
            || writes_flow(&scope)
            || writes_dashboard(&scope);
        let with_tools = tools_work
            && if authoring {
                rounds
                    < if writes_dashboard(&scope) {
                        BOARD_ROUNDS
                    } else {
                        PLAN_ROUNDS
                    }
            } else {
                execute_round(rounds)
            };
        // In a dashboard's chat, a round after a tool's answer starts with the model thinking
        // again, not still at the tool: the next round there can take minutes.
        if rounds > 0
            && writes_dashboard(&scope)
            && tx.send(ChatEvent::Step("thinking".into())).await.is_err()
        {
            return;
        }
        match complete(
            &provider,
            &conversation,
            with_tools.then_some((scope.as_str(), drawing.is_some(), env.owner)),
            think_less,
            &tx,
        )
        .await
        .map(|(outcome, counted)| {
            used = Some(counted);
            outcome
        }) {
            Ok(Outcome::Text(said)) => {
                text.push_str(&said);
                // It stopped after a refusal, with rounds to spare: once, it is told to go on.
                if refused.is_some()
                    && !drafted_once
                    && !pressed
                    && with_tools
                    && rounds + 1 < BOARD_ROUNDS
                {
                    pressed = true;
                    if !said.trim().is_empty() {
                        text.push_str("\n\n");
                        if tx.send(ChatEvent::Delta("\n\n".into())).await.is_err() {
                            return;
                        }
                        conversation.items.push(Item::Assistant(said));
                    }
                    conversation.items.push(Item::User(
                        "(From Irori, not the person.) The change is not on the page: your last \
                         propose_dashboard was refused and nothing was drafted. Do not answer \
                         with words only. Write every file of the page now, in full, each \
                         between a line ```file:<path> and a line ```, then call \
                         propose_dashboard."
                            .to_owned(),
                    ));
                    rounds += 1;
                    continue;
                }
                if let Some(why) = refused.filter(|_| !drafted_once) {
                    let note = format!(
                        "\n\nThe dashboard was not drafted. The last try was refused: {}. Ask \
                         again to have the assistant try once more.",
                        why.trim_start_matches("The draft was not shown: ")
                            .trim_end_matches('.')
                    );
                    if tx.send(ChatEvent::Delta(note.clone())).await.is_err() {
                        return;
                    }
                    text.push_str(&note);
                }
                break;
            }
            Ok(Outcome::Tools { said, calls }) => {
                // A model often says a word before it reaches for a tool. The page already has
                // it, so the answer carries on below it.
                if !said.trim().is_empty() {
                    text.push_str(&said);
                    text.push_str("\n\n");
                    if tx.send(ChatEvent::Delta("\n\n".into())).await.is_err() {
                        return;
                    }
                    conversation.items.push(Item::Assistant(said));
                }
                for mut call in calls {
                    if tx.send(ChatEvent::Step(call.name.clone())).await.is_err() {
                        return;
                    }
                    if call.name == "propose_dashboard"
                        && let Ok(mut args) = serde_json::from_str::<Value>(&call.arguments)
                        && args.is_object()
                    {
                        // Files from an answer that was cut off are not whole: they are
                        // not kept for a call that puts only the dashboard.toml right.
                        if args.get(CUT_OFF) == Some(&Value::Bool(true)) {
                            last_files = None;
                        } else if has_files(&args) {
                            last_files = args.get("files").cloned();
                        } else if let Some(files) = &last_files {
                            args["files"] = files.clone();
                            call.arguments = args.to_string();
                        }
                    }
                    let before = drawing.clone();
                    let mut removals = Vec::new();
                    let mut proposed = None;
                    let mut suggested = None;
                    let mut drafted = None;
                    let result = run_tool(
                        &env,
                        &scope,
                        &picture,
                        &call,
                        &mut drawing,
                        Asked {
                            removals: &mut removals,
                            added: &mut added,
                            proposed: &mut proposed,
                            flow: &mut suggested,
                            dashboard: &mut drafted,
                        },
                    )
                    .await;
                    if let Some(helper) = proposed
                        && tx.send(ChatEvent::Helper(helper)).await.is_err()
                    {
                        return;
                    }
                    if let Some(flow) = suggested
                        && tx.send(ChatEvent::Flow(flow)).await.is_err()
                    {
                        return;
                    }
                    if call.name == "propose_dashboard" {
                        if drafted.is_some() {
                            drafted_once = true;
                            refused = None;
                        } else {
                            // What it was sent, besides the files, so a refusal can be
                            // understood from the log.
                            let sent: Value =
                                serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
                            let files: Vec<&str> = sent["files"]
                                .as_object()
                                .map(|files| files.keys().map(String::as_str).collect())
                                .unwrap_or_default();
                            let dashboard: String =
                                sent["dashboard"].to_string().chars().take(400).collect();
                            let made_by_irori = sent[IRORI_MADE] == true;
                            let cut_off = sent[CUT_OFF] == true;
                            tracing::info!(
                                %scope, %result, id = %sent["id"], %dashboard, ?files,
                                made_by_irori, cut_off, "a dashboard proposal was refused"
                            );
                            refused = Some(result.clone());
                        }
                    }
                    if let Some(draft) = drafted
                        && tx.send(ChatEvent::Dashboard(draft)).await.is_err()
                    {
                        return;
                    }
                    if !removals.is_empty() && tx.send(ChatEvent::Confirm(removals)).await.is_err()
                    {
                        return;
                    }
                    if drawing != before
                        && let Some(drawn) = &drawing
                        && tx
                            .send(ChatEvent::Plan(Box::new(drawn.clone())))
                            .await
                            .is_err()
                    {
                        return;
                    }
                    conversation.tool(&call, &result);
                }
                rounds += 1;
            }
            Err(error) if error == CLIENT_LEFT => return,
            // A small local model may not take tools at all. It still has the picture of the
            // home in its prompt, so it is asked again without them.
            // A dashboard is drafted only through its tool: without tools the page would be
            // written into the chat as code, and nothing drafted.
            Err(error) if with_tools && error.contains("does not support tools") => {
                if writes_dashboard(&scope) {
                    tracing::info!(%scope, "the model takes no tools, so it cannot draft");
                    let _ = tx
                        .send(ChatEvent::Error(NO_TOOLS_FOR_DASHBOARD.to_owned()))
                        .await;
                    return;
                }
                tools_work = false;
            }
            Err(error) if think_less && error.to_ascii_lowercase().contains("reasoning") => {
                think_less = false;
            }
            Err(error) => {
                // In Irori's own log too, so the reason outlives the chat it was shown in.
                let error = scrub(&error, &key);
                tracing::warn!(%scope, %error, "the assistant's model failed");
                let _ = tx.send(ChatEvent::Error(explained(&error))).await;
                return;
            }
        }
    }
    let text = text.trim_end().to_owned();
    if tx.is_closed() {
        return;
    }
    if text.is_empty() {
        let _ = tx
            .send(ChatEvent::Error("The model did not answer.".into()))
            .await;
        return;
    }
    let said = [
        Remembered {
            role: Role::User,
            body: message,
        },
        Remembered {
            role: Role::Assistant,
            body: text,
        },
    ];
    let used = used.map(|used| Usage {
        used,
        size: provider.context(),
    });
    // The answer was drawn from what they had when they asked. If something of it has stopped
    // being theirs in the meantime, it is not kept, and nor is what came before.
    if !env.owner
        && let Some(user) = &env.user
    {
        match keep_to_reach(env.db, user, &reach_now(&env, user).await) {
            Ok(false) => {}
            Ok(true) => {
                let _ = tx
                    .send(ChatEvent::Error(
                        "Your rooms changed while this was being answered, so it is not kept. \
                         Ask again."
                            .to_owned(),
                    ))
                    .await;
                return;
            }
            Err(error) => {
                let _ = tx.send(ChatEvent::Error(error)).await;
                return;
            }
        }
    }
    if let Err(error) = store_turns(env.db, &memory, said, used) {
        let _ = tx.send(ChatEvent::Error(error)).await;
        return;
    }
    let _ = tx.send(ChatEvent::Done).await;
}

/// Asks the cloud model that was just set up one small thing, to find out whether it answers:
/// a key that is wrong, a model name with a typo and an endpoint that isn't one all look the
/// same until somebody asks a question, and then the question is what fails. Nothing is
/// remembered of it.
pub async fn check(config: &Config) -> Result<(), String> {
    let file = load_file(&config.dir().await);
    if !file.offers(Mode::Cloud) {
        return Err("No cloud model is chosen.".to_owned());
    }
    let key = config.assistant_key().await.unwrap_or_default();
    let provider = provider_for(&file, Mode::Cloud, &key, 0, None, &config.dir().await)?;
    let conversation =
        Conversation::from_turns("Answer with the one word: ok", &[], "Are you there?");
    let (tx, mut rx) = mpsc::channel(64);
    // Whatever it says is listened to and let go: that it said anything is the answer.
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let asked = complete(&provider, &conversation, None, false, &tx);
    match tokio::time::timeout(Duration::from_secs(30), asked).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(explained(&scrub(&error, &key))),
        Err(_) => Err("The provider did not answer within half a minute.".to_owned()),
    }
}

/// The most of a provider's list of models that is read: far more than any provider's.
const MOST_LISTED: usize = 4 * 1024 * 1024;

/// The models a cloud provider says its key can use, to suggest in the Settings card while the
/// model is typed. `body` is the card's fields as they are: `preset`, `base_url` and `api_key`,
/// each optional, the saved one standing in for any left out. Nothing of the home is sent, only
/// the key. Anything that goes wrong is an empty list: no suggestions, and the model is typed.
///
/// The saved key only goes where it was saved for. Fields that name another provider or
/// endpoint, with no key typed, are asked nothing, except an OpenAI-compatible endpoint, which
/// is asked with no key at all.
pub async fn models(config: &Config, body: &Value) -> Vec<String> {
    let file = load_file(&config.dir().await);
    let named = body.get("preset").and_then(Value::as_str);
    let preset = match named {
        None => file.cloud.preset,
        Some(name) => match preset_named(name) {
            Some(preset) => preset,
            None => return Vec::new(),
        },
    };
    let base = match body.get("base_url").and_then(Value::as_str) {
        Some(url) => url.to_owned(),
        None if named.is_some() => preset.default_base_url().to_owned(),
        None => file.cloud.base_url.clone(),
    };
    let base = base.trim().trim_end_matches('/');
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Vec::new();
    }
    let typed = body
        .get("api_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty());
    let saved_for_here =
        preset == file.cloud.preset && base == file.cloud.base_url.trim().trim_end_matches('/');
    let key = match typed {
        Some(key) => key.to_owned(),
        None if saved_for_here => config.assistant_key().await.unwrap_or_default(),
        None => String::new(),
    };
    if key.is_empty() && preset != CloudPreset::Compatible {
        return Vec::new();
    }
    let Ok(client) = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        // A redirect would carry the key somewhere nobody named.
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return Vec::new();
    };
    let request = if preset.is_anthropic() {
        client
            .get(format!("{base}/v1/models?limit=1000"))
            .header("x-api-key", &key)
            .header("anthropic-version", "2023-06-01")
    } else if key.is_empty() {
        client.get(format!("{base}/models"))
    } else {
        client.get(format!("{base}/models")).bearer_auth(&key)
    };
    let Ok(mut response) = request.send().await else {
        return Vec::new();
    };
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|length| length > MOST_LISTED as u64)
    {
        return Vec::new();
    }
    let mut read = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if read.len() + chunk.len() <= MOST_LISTED => {
                read.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            _ => return Vec::new(),
        }
    }
    // Anthropic's comes newest first, which is the order worth keeping. The others' has none.
    model_names(&read, !preset.is_anthropic())
}

fn preset_named(name: &str) -> Option<CloudPreset> {
    match name {
        "openai" => Some(CloudPreset::Openai),
        "anthropic" => Some(CloudPreset::Anthropic),
        "grok" => Some(CloudPreset::Grok),
        "compatible" => Some(CloudPreset::Compatible),
        _ => None,
    }
}

/// The model ids in a provider's answer to `/models`: `{"data": [{"id": …}, …]}`, the shape
/// OpenAI, Anthropic and xAI all answer with. Anything else is no models.
fn model_names(body: &[u8], sorted: bool) -> Vec<String> {
    let Ok(answer) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let Some(listed) = answer.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    let mut names = Vec::new();
    for id in listed.iter().filter_map(|model| model.get("id")?.as_str()) {
        let id = id.trim();
        if id.is_empty() || id.len() > 200 || !seen.insert(id) {
            continue;
        }
        names.push(id.to_owned());
        if names.len() == 1000 {
            break;
        }
    }
    if sorted {
        names.sort();
    }
    names
}

enum Outcome {
    Text(String),
    /// The model wants tools run. `said` is whatever it wrote first, already sent to the page.
    Tools {
        said: String,
        calls: Vec<ToolCall>,
    },
}

enum Provider {
    OpenAi {
        url: String,
        key: String,
        model: String,
        effort: Option<String>,
    },
    Anthropic {
        url: String,
        key: String,
        model: String,
        effort: Option<String>,
    },
    Ollama {
        model: String,
        think: bool,
        effort: Option<String>,
        /// The context it is loaded with, in tokens.
        context: u64,
    },
    /// The person's own Claude Code, run on this machine.
    Claude(claude::Settings),
}

impl Provider {
    /// The effort asked for, when one was.
    fn effort(&self) -> Option<&str> {
        match self {
            Self::OpenAi { effort, .. }
            | Self::Anthropic { effort, .. }
            | Self::Ollama { effort, .. } => effort.as_deref(),
            Self::Claude(settings) => {
                Some(settings.effort.as_str()).filter(|effort| !effort.is_empty())
            }
        }
    }

    fn local(&self) -> bool {
        matches!(self, Self::Ollama { .. })
    }

    fn quiet(&self) -> Duration {
        if self.local() { QUIET_LOCAL } else { QUIET }
    }

    /// How many tokens of context the model has, where Irori is the one who set it: a model
    /// on this machine. A cloud model's is its provider's to know.
    fn context(&self) -> Option<u64> {
        match self {
            Self::Ollama { context, .. } => Some(*context),
            _ => None,
        }
    }
}

/// `context` is what the model in use is loaded with, for a model on this machine.
fn provider_for(
    file: &AssistantFile,
    connection: Mode,
    key: &str,
    context: u64,
    effort: Option<String>,
    data_dir: &Path,
) -> Result<Provider, String> {
    match connection {
        Mode::Local => Ok(Provider::Ollama {
            think: file.local.tag == DEFAULT_TAG,
            model: file.local.tag.clone(),
            context,
            effort,
        }),
        Mode::Cloud if file.cloud.preset.is_anthropic() => Ok(Provider::Anthropic {
            url: format!("{}/v1/messages", file.cloud.base_url),
            key: key.to_owned(),
            model: file.cloud.model.clone(),
            effort,
        }),
        Mode::Cloud => Ok(Provider::OpenAi {
            url: format!("{}/chat/completions", file.cloud.base_url),
            key: key.to_owned(),
            model: file.cloud.model.clone(),
            effort,
        }),
        Mode::Subscription => Ok(Provider::Claude(claude::Settings {
            path: claude::locate().ok_or("Irori cannot find Claude Code on this machine.")?,
            model: file.subscription.model.clone(),
            effort: effort.unwrap_or_default(),
            work_dir: data_dir.join("claude"),
        })),
        Mode::Off => Err("Choose a model in Settings.".into()),
    }
}

/// What Anthropic said of the cloud model's effort levels: when, for which address, and the
/// levels. Cleared when the key changes.
type Said = (Instant, String, Vec<String>);
static ANTHROPIC_LEVELS: Mutex<Option<Said>> = Mutex::new(None);

/// The effort levels the cloud model takes. Anthropic is asked in the background, once in a
/// while, so that reading the status never waits for it. While it is asked again, the levels
/// it gave before still count; before its first answer, there are none.
async fn cloud_efforts(file: &AssistantFile, config: &Config, ready: bool) -> Vec<String> {
    if !file.cloud.preset.is_anthropic() {
        return irori_assist::named_efforts(file.cloud.preset, &file.cloud.model);
    }
    if !ready {
        return Vec::new();
    }
    let Some(url) = model_address(&file.cloud.base_url, &file.cloud.model) else {
        return Vec::new();
    };
    let known = {
        let mut said = ANTHROPIC_LEVELS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let known = said
            .as_ref()
            .filter(|(_, asked, _)| *asked == url)
            .map(|(at, _, levels)| (*at, levels.clone()));
        if let Some((at, levels)) = &known {
            // No answer is asked again after 5 minutes. An answer stands for an hour.
            let fresh = if levels.is_empty() { 300 } else { 3600 };
            if at.elapsed() < Duration::from_secs(fresh) {
                return levels.clone();
            }
        }
        // Marked as asked now, so that only one question is on its way. What it said before
        // stays until it answers.
        let levels = known.map(|(_, levels)| levels).unwrap_or_default();
        *said = Some((Instant::now(), url.clone(), levels.clone()));
        levels
    };
    let key = config.assistant_key().await.unwrap_or_default();
    tokio::spawn(async move {
        let levels = described_by_anthropic(&url, &key).await;
        keep_levels(&url, levels);
    });
    known
}

/// The effort levels of the cloud model, asked of Anthropic now when Irori has none yet: for
/// a question that names an effort, right after Irori starts.
async fn cloud_efforts_now(file: &AssistantFile, config: &Config) -> Vec<String> {
    let Some(url) = model_address(&file.cloud.base_url, &file.cloud.model) else {
        return Vec::new();
    };
    let key = config.assistant_key().await.unwrap_or_default();
    let levels = described_by_anthropic(&url, &key).await.unwrap_or_default();
    if !levels.is_empty() {
        *ANTHROPIC_LEVELS
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), url, levels.clone()));
    }
    levels
}

/// Keeps what Anthropic said for `url`, unless the key changed meanwhile, which cleared it.
/// When it did not answer, the levels it gave before still stand, for 5 minutes more.
fn keep_levels(url: &str, levels: Option<Vec<String>>) {
    let mut said = ANTHROPIC_LEVELS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some((at, asked, known)) = said.as_mut() else {
        return;
    };
    if asked != url {
        return;
    }
    match levels {
        Some(levels) if !levels.is_empty() => {
            *at = Instant::now();
            *known = levels;
        }
        // Asked again in 5 minutes, also when there were levels before.
        _ if !known.is_empty() => {
            let now = Instant::now();
            *at = now
                .checked_sub(Duration::from_secs(3600 - 300))
                .unwrap_or(now);
        }
        _ => *at = Instant::now(),
    }
}

/// `{base}/v1/models/{model}`, with the model name encoded as one part of the path.
fn model_address(base: &str, model: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(&format!("{base}/v1/models")).ok()?;
    url.path_segments_mut().ok()?.push(model);
    Some(url.to_string())
}

async fn described_by_anthropic(url: &str, key: &str) -> Option<Vec<String>> {
    let response = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        // A redirect would carry the key somewhere nobody named.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?
        .get(url)
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let said = response.json::<Value>().await.ok()?;
    Some(irori_assist::anthropic_efforts(&said))
}

struct Conversation {
    system: String,
    items: Vec<Item>,
}

enum Item {
    User(String),
    /// What the person said, with the file they gave to look at.
    Shown(String, Attachment),
    Assistant(String),
    Call(ToolCall),
    Result {
        id: String,
        name: String,
        body: String,
    },
}

impl Conversation {
    fn from_turns(system: &str, turns: &[Remembered], message: &str) -> Self {
        let mut items = Vec::new();
        for turn in turns {
            items.push(match turn.role {
                Role::User => Item::User(turn.body.clone()),
                Role::Assistant => Item::Assistant(turn.body.clone()),
            });
        }
        items.push(Item::User(message.to_owned()));
        Self {
            system: system.to_owned(),
            items,
        }
    }

    fn tool(&mut self, call: &ToolCall, result: &str) {
        self.items.push(Item::Call(call.clone()));
        self.items.push(Item::Result {
            id: call.id.clone(),
            name: call.name.clone(),
            body: fitted(result, most_answer(&call.name)),
        });
    }

    /// About how many tokens all of it is, for a provider that doesn't count them: four
    /// characters a token, which is roughly right for English and for the lists Irori writes.
    fn about(&self) -> u64 {
        let chars: usize = self.system.chars().count()
            + self
                .items
                .iter()
                .map(|item| match item {
                    Item::User(text) | Item::Assistant(text) => text.chars().count(),
                    // A picture is read as about a thousand words, whatever its size.
                    Item::Shown(text, _) => text.chars().count() + 6_000,
                    Item::Call(call) => call.name.len() + call.arguments.chars().count(),
                    Item::Result { body, .. } => body.chars().count(),
                })
                .sum::<usize>();
        tokens_in(chars)
    }
}

fn tokens_in(chars: usize) -> u64 {
    (chars as u64).div_ceil(4)
}

/// How much of a model's context a conversation took, as of its last answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Usage {
    /// Tokens: everything the model was sent for its last answer, and that answer.
    pub used: u64,
    /// The context it had, when Irori knows: a model on this machine.
    pub size: Option<u64>,
}

async fn complete(
    provider: &Provider,
    conversation: &Conversation,
    // The conversation whose tools are offered, when any are, whether the person asking sent
    // a plan to draw on, and whether they are an owner.
    tools_for: Option<(&str, bool, bool)>,
    // Whether to ask a reasoning model to think less, where the provider is known to take it.
    think_less: bool,
    tx: &mpsc::Sender<ChatEvent>,
) -> Result<(Outcome, u64), String> {
    let client = client();
    let (request, key) = match provider {
        Provider::Claude(settings) => {
            return complete_claude(settings, conversation, tools_for, tx).await;
        }
        Provider::OpenAi {
            url,
            key,
            model,
            effort,
        } => {
            let body = openai_body(
                url,
                model,
                effort.as_deref(),
                conversation,
                tools_for,
                think_less,
            );
            (client.post(url).bearer_auth(key).json(&body), key.as_str())
        }
        Provider::Anthropic {
            url,
            key,
            model,
            effort,
        } => {
            let body = anthropic_body(model, effort.as_deref(), conversation, tools_for);
            (
                client
                    .post(url)
                    .header("x-api-key", key)
                    .header("anthropic-version", "2023-06-01")
                    .json(&body),
                key.as_str(),
            )
        }
        Provider::Ollama {
            model,
            think,
            context,
            effort,
        } => {
            let mut body = json!({
                "model": model,
                "stream": true,
                "messages": ollama_messages(conversation),
            });
            // The same context it was loaded with: another would have Ollama load it again.
            body["options"] = json!({ "num_ctx": context });
            body["keep_alive"] = json!(KEEP_LOADED);
            if let Some(effort) = effort {
                body["think"] = json!(effort);
            } else if *think {
                body["think"] = json!(false);
            }
            if let Some((scope, drawing, owner)) = tools_for {
                body["tools"] = openai_tools(scope, drawing, owner);
            }
            (client.post(format!("{OLLAMA}/api/chat")).json(&body), "")
        }
    };
    let quiet = provider.quiet();
    let response = waited(tx, quiet, request.send())
        .await?
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let hint = match provider.effort() {
            Some(effort) => format!(
                " The model may not accept the effort \"{effort}\". Select a lower effort, or \
                 Effort: default, and ask again."
            ),
            None => String::new(),
        };
        return Err(format!(
            "the model refused ({status}): {}{hint}",
            scrub(&body, key)
        ));
    }
    let mut stream = response.bytes_stream();
    let mut text = String::new();
    let mut parts = Vec::new();
    // Whether the answer stopped at its length limit rather than because it was done.
    let mut cut_off = false;
    let mut counted = (None, None);
    let mut openai = OpenAiParser::default();
    let mut ollama = OllamaParser::default();
    let mut anthropic = AnthropicParser::default();
    // A dashboard being written: its call's index, its arguments so far, and when what it held
    // was last sent, so the page sees it take shape without being sent it on every piece.
    let mut board: Option<(usize, String, Option<Instant>)> = None;
    // A dashboard's files written in the answer's words (`irori_assist::FileBlocks`): they go
    // to the page as they arrive, not into the chat, and into the call that names them.
    let mut blocks = tools_for
        .filter(|(scope, _, _)| writes_dashboard(scope))
        .map(|_| irori_assist::FileBlocks::default());
    let mut written: Vec<(String, String)> = Vec::new();
    let mut shown_at: Option<Instant> = None;
    while let Some(chunk) = waited(tx, quiet, stream.next()).await? {
        let chunk = chunk.map_err(|error| error.to_string())?;
        let pieces: Vec<Piece> = match provider {
            Provider::OpenAi { .. } => openai.push(&chunk),
            Provider::Ollama { .. } => ollama.push(&chunk),
            Provider::Anthropic { .. } => anthropic.push(&chunk),
            Provider::Claude(_) => Vec::new(),
        };
        for piece in pieces {
            match piece {
                Piece::Text(delta) => {
                    let pieces = match blocks.as_mut() {
                        Some(blocks) => blocks.push(&delta),
                        None => vec![irori_assist::Block::Said(delta)],
                    };
                    if !take_blocks(pieces, &mut text, &mut written, &mut shown_at, tx).await {
                        return Err(CLIENT_LEFT.to_owned());
                    }
                }
                Piece::Tool {
                    index,
                    id,
                    name,
                    arguments,
                } => {
                    if name.as_deref() == Some("propose_dashboard") {
                        board = Some((index, String::new(), None));
                        if tx
                            .send(ChatEvent::Step("propose_dashboard".into()))
                            .await
                            .is_err()
                        {
                            return Err(CLIENT_LEFT.to_owned());
                        }
                    }
                    if let Some((at, so_far, sent)) = board.as_mut()
                        && *at == index
                    {
                        so_far.push_str(&arguments);
                        if sent.is_none_or(|sent| sent.elapsed() >= BUILDING_EVERY) {
                            *sent = Some(Instant::now());
                            let files: Vec<Value> = irori_assist::partial_files(so_far)
                                .into_iter()
                                .map(|(path, text, open)| json!([path, text, open]))
                                .collect();
                            let building = json!({ "files": files, "bytes": so_far.len() });
                            // Files written in the words were shown already; a call that
                            // carries none has nothing to add.
                            if !files.is_empty()
                                && tx.send(ChatEvent::Building(building)).await.is_err()
                            {
                                return Err(CLIENT_LEFT.to_owned());
                            }
                        }
                    }
                    parts.push((index, id, name, arguments));
                }
                Piece::Usage { prompt, output } => {
                    counted = (prompt.or(counted.0), output.or(counted.1));
                }
                Piece::CutOff => cut_off = true,
                Piece::Done => {}
            }
        }
    }
    if let Some(blocks) = blocks.as_mut() {
        let rest = blocks.finish();
        if !take_blocks(rest, &mut text, &mut written, &mut shown_at, tx).await {
            return Err(CLIENT_LEFT.to_owned());
        }
        // The page as it ended, whenever the last piece was shown.
        if !written.is_empty()
            && tx
                .send(ChatEvent::Building(building_of(&written)))
                .await
                .is_err()
        {
            return Err(CLIENT_LEFT.to_owned());
        }
    }
    if cut_off {
        tracing::warn!(
            scope = tools_for.map(|(scope, _, _)| scope),
            "an answer was cut off at its length limit"
        );
    }
    // Tools asked for on the round that wasn't offered any are ignored: the words stand.
    let mut calls = if tools_for.is_some() {
        assemble(&parts)
    } else {
        Vec::new()
    };
    with_written(&mut calls, &written, tools_for, cut_off);
    if cut_off {
        mark_cut_off(&mut calls);
    }
    // What the provider counted, and where it didn't, about what the words come to. A count
    // of what it was sent that is under half of that is a provider counting only what it had
    // not already read, so the estimate stands in for it.
    let about = conversation.about();
    let prompt = counted
        .0
        .filter(|prompt| *prompt >= about / 2)
        .unwrap_or(about);
    let used = prompt + counted.1.unwrap_or_else(|| tokens_in(text.chars().count()));
    if calls.is_empty() {
        Ok((Outcome::Text(text), used))
    } else {
        Ok((Outcome::Tools { said: text, calls }, used))
    }
}

/// What an OpenAI-shaped endpoint is sent.
fn openai_body(
    url: &str,
    model: &str,
    effort: Option<&str>,
    conversation: &Conversation,
    tools_for: Option<(&str, bool, bool)>,
    think_less: bool,
) -> Value {
    let mut body = json!({
        "model": model,
        "stream": true,
        "messages": openai_messages(conversation),
    });
    if let Some(effort) = effort {
        body["reasoning_effort"] = json!(effort);
    }
    // Only where it is known to be understood: an endpoint that merely speaks the
    // same shape may refuse a field it has not heard of.
    if url.starts_with("https://api.openai.com/") || url.starts_with("https://api.x.ai/") {
        body["stream_options"] = json!({ "include_usage": true });
    }
    if let Some((scope, drawing, owner)) = tools_for {
        body["tools"] = openai_tools(scope, drawing, owner);
    }
    // Asked to think less only when the person did not choose an effort.
    if think_less && effort.is_none() && url.starts_with("https://api.x.ai/") {
        body["reasoning_effort"] = json!("low");
    }
    body
}

/// What Anthropic is sent.
fn anthropic_body(
    model: &str,
    effort: Option<&str>,
    conversation: &Conversation,
    tools_for: Option<(&str, bool, bool)>,
) -> Value {
    let mut body = json!({
        "model": model,
        // A whole floor is a long list of walls: drawing gets room to finish one.
        // A whole dashboard, a page with its script, longer still.
        "max_tokens": match tools_for {
            // A page of 30 KB, full of icons, came to more than 16,000 and was cut off.
            Some((scope, _, _)) if writes_dashboard(scope) => 32_000,
            Some((_, true, _)) => 4096,
            _ => 1024,
        },
        "stream": true,
        "system": conversation.system,
        "messages": anthropic_messages(conversation),
    });
    if let Some(effort) = effort {
        body["output_config"] = json!({ "effort": effort });
        // Thinking is counted in the answer's length, so an effort needs at least
        // 16,000. A dashboard keeps its larger room.
        let room = body["max_tokens"].as_u64().unwrap_or(0).max(16_000);
        body["max_tokens"] = json!(room);
    }
    if let Some((scope, drawing, owner)) = tools_for {
        body["tools"] = anthropic_tools(scope, drawing, owner);
    }
    body
}

/// Puts a dashboard's files written in the answer's words into the `propose_dashboard` call
/// that names the dashboard, and makes that call when the model made none.
fn with_written(
    calls: &mut Vec<ToolCall>,
    written: &[(String, String)],
    tools_for: Option<(&str, bool, bool)>,
    cut_off: bool,
) {
    // Files written in the words with no call after them still make a draft: the call is
    // made for the model, and a dashboard.toml it left out is taken from what is there.
    if !written.is_empty()
        && !calls.iter().any(|call| call.name == "propose_dashboard")
        && let Some(id) = tools_for.and_then(|(scope, _, _)| scope.strip_prefix("dashboard:"))
    {
        calls.push(ToolCall {
            id: format!("irori_files_{}", calls.len()),
            name: "propose_dashboard".to_owned(),
            // Marked as Irori's own, so a refusal can say that no call came, and the log too,
            // and whether the answer was cut off before the call could come.
            arguments: json!({ "id": id, IRORI_MADE: true, CUT_OFF: cut_off }).to_string(),
        });
    }
    // A dashboard's files written in the words go with the call that names the dashboard,
    // unless the call carries files of its own.
    if !written.is_empty() {
        for call in calls
            .iter_mut()
            .filter(|call| call.name == "propose_dashboard")
        {
            let mut args: Value = serde_json::from_str(&call.arguments).unwrap_or(json!({}));
            if !has_files(&args) && args.is_object() {
                // A dashboard.toml written as a file is the dashboard's description, not part
                // of its page: it stands for `dashboard` when the call has none.
                let mut files = serde_json::Map::new();
                for (path, text) in written {
                    if path == irori_types::dashboard::DESCRIPTION {
                        if args.get("dashboard").is_none_or(Value::is_null) {
                            // One that cannot be read is told to the model, rather than the
                            // dashboard's old description standing in for it unsaid.
                            match toml::from_str::<Value>(text) {
                                Ok(dashboard) => args["dashboard"] = dashboard,
                                Err(error) => {
                                    args["dashboard_error"] = error.message().to_owned().into();
                                }
                            }
                        }
                    } else {
                        files.insert(path.clone(), Value::String(text.clone()));
                    }
                }
                args["files"] = files.into();
                call.arguments = args.to_string();
            }
        }
    }
}

/// A call's `dashboard`: a JSON object, or the text of one, or dashboard.toml's own text, as
/// models send it all three ways. Null when there is none.
fn dashboard_sent(sent: Option<&Value>) -> Result<Value, String> {
    match sent {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(Value::Null),
        Some(Value::String(text)) => serde_json::from_str::<Value>(text)
            .or_else(|json| {
                toml::from_str::<Value>(text)
                    .map_err(|_| format!("it is neither JSON nor TOML: {json}"))
            })
            .and_then(|value| match value {
                Value::Object(_) => Ok(value),
                _ => Err("it is not an object of dashboard.toml's fields".to_owned()),
            }),
        Some(value @ Value::Object(_)) => Ok(value.clone()),
        Some(_) => Err("it is not an object of dashboard.toml's fields".to_owned()),
    }
}

/// Marks every `propose_dashboard` call of an answer that reached its length limit, the
/// model's own as well as the one Irori makes, so none drafts files that are not whole. A call
/// cut off in the middle of its arguments is marked too, as an object of that alone.
fn mark_cut_off(calls: &mut [ToolCall]) {
    for call in calls
        .iter_mut()
        .filter(|call| call.name == "propose_dashboard")
    {
        let mut args: Value = serde_json::from_str(&call.arguments).unwrap_or(json!({}));
        if !args.is_object() {
            args = json!({});
        }
        args[CUT_OFF] = true.into();
        call.arguments = args.to_string();
    }
}

/// Whether a `propose_dashboard` call carries files of its own.
fn has_files(args: &Value) -> bool {
    args.get("files").is_some_and(|files| match files {
        Value::Object(files) => !files.is_empty(),
        Value::String(files) => !files.trim().is_empty(),
        _ => false,
    })
}

/// Takes what a piece of an answer turned out to be: words go to the page and into `text`,
/// files into `written`, and every so often the files so far to the page. False when the page
/// has gone.
async fn take_blocks(
    blocks: Vec<irori_assist::Block>,
    text: &mut String,
    written: &mut Vec<(String, String)>,
    shown_at: &mut Option<Instant>,
    tx: &mpsc::Sender<ChatEvent>,
) -> bool {
    let mut grew = false;
    for block in blocks {
        match block {
            irori_assist::Block::Said(said) => {
                text.push_str(&said);
                if tx.send(ChatEvent::Delta(said)).await.is_err() {
                    return false;
                }
            }
            // Written again in the same answer, as a model correcting itself does: the new one
            // stands, rather than both one after the other.
            irori_assist::Block::Opened(path) => {
                written.retain(|(known, _)| *known != path);
            }
            irori_assist::Block::File { path, text: more } => {
                match written.iter_mut().find(|(known, _)| *known == path) {
                    Some((_, whole)) => whole.push_str(&more),
                    None => written.push((path, more)),
                }
                grew = true;
            }
        }
    }
    if grew && shown_at.is_none_or(|at| at.elapsed() >= BUILDING_EVERY) {
        *shown_at = Some(Instant::now());
        if tx
            .send(ChatEvent::Step("propose_dashboard".into()))
            .await
            .is_err()
            || tx
                .send(ChatEvent::Building(building_of(written)))
                .await
                .is_err()
        {
            return false;
        }
    }
    true
}

/// The files written so far, as the page is sent them: the last one is still being written.
fn building_of(written: &[(String, String)]) -> Value {
    let last = written.len().saturating_sub(1);
    let files: Vec<Value> = written
        .iter()
        .enumerate()
        .map(|(n, (path, text))| json!([path, text, n == last]))
        .collect();
    let bytes: usize = written.iter().map(|(_, text)| text.len()).sum();
    json!({ "files": files, "bytes": bytes })
}

/// How often the page is sent a dashboard as the model writes it.
const BUILDING_EVERY: Duration = Duration::from_millis(250);

/// One round through the person's own Claude Code. It is asked as a plain model: Irori's tools
/// are described in the prompt and come back as `<tool_call>` blocks, so that Irori runs them
/// under its own checks and Claude Code's tools stay off.
async fn complete_claude(
    settings: &claude::Settings,
    conversation: &Conversation,
    tools_for: Option<(&str, bool, bool)>,
    tx: &mpsc::Sender<ChatEvent>,
) -> Result<(Outcome, u64), String> {
    let tools = tools_for.map(|(scope, drawing, owner)| anthropic_tools(scope, drawing, owner));
    let said: Vec<(&str, String)> = conversation
        .items
        .iter()
        .map(|item| match item {
            Item::User(text) | Item::Shown(text, _) => ("user", text.clone()),
            Item::Assistant(text) => ("assistant", text.clone()),
            Item::Call(call) => (
                "assistant",
                format!(
                    "<tool_call>{}</tool_call>",
                    json!({
                        "name": call.name,
                        "arguments": serde_json::from_str::<Value>(&call.arguments)
                            .unwrap_or(Value::Null),
                    })
                ),
            ),
            Item::Result { name, body, .. } => ("tool_result", format!("{name}: {body}")),
        })
        .collect();
    let prompt = claude::prompt(&conversation.system, tools.as_ref(), &said);
    let mut run = claude::Run::start(settings, &prompt).await?;
    let mut splitter = claude::Splitter::default();
    let mut text = String::new();
    let mut counted = (None, None);
    // Whether the answer stopped at its length limit rather than because it was done.
    let mut cut_off = false;
    // A dashboard's files written in the answer's words, as in `complete`.
    let mut blocks = tools_for
        .filter(|(scope, _, _)| writes_dashboard(scope))
        .map(|_| irori_assist::FileBlocks::default());
    let mut written: Vec<(String, String)> = Vec::new();
    let mut shown_at: Option<Instant> = None;
    let mut show = async |words: String, text: &mut String| {
        if words.is_empty() {
            return Ok(());
        }
        let pieces = match blocks.as_mut() {
            Some(blocks) => blocks.push(&words),
            None => vec![irori_assist::Block::Said(words)],
        };
        if take_blocks(pieces, text, &mut written, &mut shown_at, tx).await {
            Ok(())
        } else {
            Err(CLIENT_LEFT.to_owned())
        }
    };
    while let Some(event) = waited(tx, QUIET, run.next())
        .await?
        .map_err(|error| claude_said(&error))?
    {
        match event {
            // With no tools on offer, a block that looks like a call is part of the answer.
            claude::Event::Text(delta) if tools.is_none() => show(delta, &mut text).await?,
            claude::Event::Text(delta) => show(splitter.push(&delta), &mut text).await?,
            claude::Event::CutOff => cut_off = true,
            claude::Event::Done {
                text: whole,
                failed,
                cut_off: stopped,
                prompt,
                output,
            } => {
                if failed {
                    return Err(claude_said(if whole.is_empty() {
                        "Claude Code reported an error."
                    } else {
                        &whole
                    }));
                }
                // An older Claude Code does not stream: the whole answer comes at the end.
                let whole = if tools.is_none() {
                    whole
                } else {
                    splitter.push(&whole)
                };
                show(whole, &mut text).await?;
                counted = (prompt, output);
                cut_off |= stopped;
            }
        }
    }
    let (rest, mut calls) = splitter.finish();
    show(rest, &mut text).await?;
    if let Some(blocks) = blocks.as_mut() {
        let rest = blocks.finish();
        if !take_blocks(rest, &mut text, &mut written, &mut shown_at, tx).await {
            return Err(CLIENT_LEFT.to_owned());
        }
        if !written.is_empty()
            && tx
                .send(ChatEvent::Building(building_of(&written)))
                .await
                .is_err()
        {
            return Err(CLIENT_LEFT.to_owned());
        }
    }
    if tools_for.is_none() {
        calls.clear();
    }
    if cut_off {
        tracing::warn!(
            scope = tools_for.map(|(scope, _, _)| scope),
            "a Claude Code answer was cut off at its length limit"
        );
    }
    with_written(&mut calls, &written, tools_for, cut_off);
    // Files that stop in the middle are not drafted, as with the other connections.
    if cut_off {
        mark_cut_off(&mut calls);
    }
    let about = conversation.about();
    let prompt = counted
        .0
        .filter(|prompt| *prompt >= about / 2)
        .unwrap_or(about);
    let used = prompt + counted.1.unwrap_or_else(|| tokens_in(text.chars().count()));
    if calls.is_empty() {
        Ok((Outcome::Text(text), used))
    } else {
        Ok((Outcome::Tools { said: text, calls }, used))
    }
}

/// What Claude Code said went wrong, with the ones a person can do something about put plainly.
fn claude_said(error: &str) -> String {
    let lower = error.to_lowercase();
    if lower.contains("/login")
        || lower.contains("not logged in")
        || lower.contains("invalid api key")
        || lower.contains("authentication")
    {
        claude::forget_login();
        return format!(
            "Claude Code is not signed in. Run `{}` in a terminal. Then ask again.",
            claude::LOGIN_COMMAND
        );
    }
    if lower.contains("limit") || lower.contains("usage") {
        return format!(
            "Claude Code reports that you are at the usage limit of your plan: {error}. Ask again \
             later, or select a different model in Settings."
        );
    }
    error.to_owned()
}

/// Waits for `work`, but not past the page leaving or the far end going quiet.
async fn waited<T>(
    tx: &mpsc::Sender<ChatEvent>,
    quiet: Duration,
    work: impl Future<Output = T>,
) -> Result<T, String> {
    tokio::select! {
        _ = tx.closed() => Err(CLIENT_LEFT.to_owned()),
        done = tokio::time::timeout(quiet, work) => done.map_err(|_| WENT_QUIET.to_owned()),
    }
}

fn openai_messages(conversation: &Conversation) -> Vec<Value> {
    let mut messages = vec![json!({"role": "system", "content": conversation.system})];
    for item in &conversation.items {
        messages.push(match item {
            Item::User(text) => json!({"role": "user", "content": text}),
            Item::Shown(text, file) => {
                let url = format!("data:{};base64,{}", file.media_type, file.data);
                let shown = if file.is_pdf() {
                    json!({"type": "file", "file": {"filename": file.said(), "file_data": url}})
                } else {
                    json!({"type": "image_url", "image_url": {"url": url}})
                };
                json!({"role": "user", "content": [{"type": "text", "text": text}, shown]})
            }
            Item::Assistant(text) => json!({"role": "assistant", "content": text}),
            Item::Call(call) => json!({
                "role": "assistant",
                "content": Value::Null,
                "tool_calls": [{
                    "id": call.id,
                    "type": "function",
                    "function": { "name": call.name, "arguments": call.arguments }
                }]
            }),
            Item::Result { id, body, .. } => {
                json!({"role": "tool", "tool_call_id": id, "content": body})
            }
        });
    }
    messages
}

fn ollama_messages(conversation: &Conversation) -> Vec<Value> {
    let mut messages = vec![json!({"role": "system", "content": conversation.system})];
    for item in &conversation.items {
        messages.push(match item {
            Item::User(text) => json!({"role": "user", "content": text}),
            Item::Shown(text, file) => {
                json!({"role": "user", "content": text, "images": [file.data]})
            }
            Item::Assistant(text) => json!({"role": "assistant", "content": text}),
            Item::Call(call) => json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "function": {
                        "name": call.name,
                        "arguments": serde_json::from_str::<Value>(&call.arguments).unwrap_or(json!({}))
                    }
                }]
            }),
            Item::Result { name, body, .. } => {
                json!({"role": "tool", "tool_name": name, "content": body})
            }
        });
    }
    messages
}

fn anthropic_messages(conversation: &Conversation) -> Vec<Value> {
    let mut messages = Vec::new();
    for item in &conversation.items {
        match item {
            Item::User(text) => messages.push(json!({"role": "user", "content": text})),
            Item::Shown(text, file) => messages.push(json!({
                "role": "user",
                "content": [
                    {
                        "type": if file.is_pdf() { "document" } else { "image" },
                        "source": {
                            "type": "base64",
                            "media_type": file.media_type,
                            "data": file.data,
                        },
                    },
                    {"type": "text", "text": text},
                ]
            })),
            Item::Assistant(text) => messages.push(json!({"role": "assistant", "content": text})),
            Item::Call(call) => messages.push(json!({
                "role": "assistant",
                "content": [{
                    "type": "tool_use",
                    "id": call.id,
                    "name": call.name,
                    "input": serde_json::from_str::<Value>(&call.arguments).unwrap_or(json!({}))
                }]
            })),
            Item::Result { id, body, .. } => messages.push(json!({
                "role": "user",
                "content": [{ "type": "tool_result", "tool_use_id": id, "content": body }]
            })),
        }
    }
    messages
}

/// What a tool call leaves for the page to ask the person, or to show them.
struct Asked<'a> {
    /// The floors and rooms the model asked to have removed, for the person to be asked about.
    removals: &'a mut Vec<Removal>,
    /// How many floors and rooms this question has had added so far.
    added: &'a mut usize,
    /// The helper the model filled the builder in with, when it did.
    proposed: &'a mut Option<Value>,
    /// The flow the model suggested for the canvas, when it did. Nothing is saved.
    flow: &'a mut Option<Value>,
    /// The dashboard draft the model wrote, when it did. Nothing is saved.
    dashboard: &'a mut Option<Value>,
}

async fn run_tool(
    env: &Env<'_>,
    scope: &str,
    status: &Status,
    call: &ToolCall,
    // The plan the person is editing, when there is one.
    drawing: &mut Option<Floorplan>,
    asked: Asked<'_>,
) -> String {
    let Asked {
        removals,
        added,
        proposed,
        flow: suggested,
        dashboard: drafted,
    } = asked;
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or(json!({}));
    // A model may ask for a tool it wasn't offered. It gets what it was offered, no more.
    if !irori_assist::tool_offered(scope, drawing.is_some(), env.owner, &call.name) {
        return format!("there is no tool `{}`", call.name);
    }
    let text = match call.name.as_str() {
        // Offered only to an owner (the check above); held to it here too.
        name if !env.owner && irori_assist::owner_only(name) => {
            return format!("there is no tool `{name}`");
        }
        "list_devices" => home_brief(&lines(env, None), HOME_CAP),
        "read_settings" => settings_brief(&settings_picture(env, status).await, TOOL_ANSWER, false),
        "list_automations" => automations_brief(
            automations(env).await.as_deref().map_err(String::as_str),
            TOOL_ANSWER,
        ),
        "get_automation" => {
            let Some(id) = args.get("id").and_then(|id| id.as_str()) else {
                return "get_automation needs an id.".to_owned();
            };
            automation_brief(env, id, TOOL_ANSWER).await
        }
        "get_device" => {
            let Some(id) = args.get("id").and_then(|id| id.as_str()) else {
                return "get_device needs an id.".to_owned();
            };
            match find_device(env, id) {
                Some(device) => {
                    let area = device
                        .area_id
                        .as_ref()
                        .and_then(|area| env.areas().into_iter().find(|known| &known.id == area))
                        .map(|area| area.name.to_string())
                        .unwrap_or_default();
                    device_brief(device.name.as_ref(), &area, &lines(env, Some(&device.id)))
                }
                None => format!(
                    "there is no device `{id}`. Give a device's name as `list_devices` has it, \
                     or one of its entity ids."
                ),
            }
        }
        "recent_states" => {
            let Some(id) = args.get("entity_id").and_then(|id| id.as_str()) else {
                return "recent_states needs an entity_id.".to_owned();
            };
            let Ok(id) = id.parse::<EntityId>() else {
                return format!("there is no entity `{id}`");
            };
            // A thing outside their rooms has no changes to tell, like one that isn't there.
            let states = if env.reach.sees_entity(&id) {
                env.history.last_day(&id).states
            } else {
                Vec::new()
            };
            if states.is_empty() {
                format!("{id} has no changes in the last 24 hours.")
            } else {
                states
                    .iter()
                    .rev()
                    .take(15)
                    .map(shown)
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }
        "read_floorplan" => {
            // What the person is drawing, when they are: that is the plan in front of them.
            let plan = drawing.clone().unwrap_or_else(|| env.floorplan());
            let asked = args.get("floor").and_then(|floor| floor.as_str());
            let floors: Vec<FloorId> = match asked.map(str::parse::<FloorId>) {
                Some(Ok(floor)) => vec![floor],
                Some(Err(_)) => return format!("there is no floor `{}`", asked.unwrap_or("")),
                None => match floor_of(scope) {
                    Some(floor) => vec![floor],
                    None => env.floors().into_iter().map(|floor| floor.id).collect(),
                },
            };
            if floors.is_empty() {
                return "The home has no floors yet, so nothing is drawn.".to_owned();
            }
            floors
                .iter()
                .map(|floor| plan_brief(env, &plan, floor))
                .collect::<Vec<_>>()
                .join("\n")
        }
        "edit_floorplan" => return draw(env, scope, &args, drawing),
        "list_entities" => entities_brief(env),
        "list_helpers" => helpers_brief(env).await,
        "helper_kinds" => irori_helpers::guide(),
        "propose_helper" => return propose(env, &args, proposed).await,
        "read_flow" => {
            if scope == NEW_AUTOMATION {
                return "Nothing is saved yet: the person is making a new automation. Write it \
                        from what they ask, and look up the devices with `list_devices`."
                    .to_owned();
            }
            let Some(id) = automation_of(scope) else {
                return "read_flow is only for one automation.".to_owned();
            };
            return match automations_call(env, "flow.source", json!({ "id": id })).await {
                Ok(value) => value["flow"].to_string(),
                Err(error) => format!("The flow cannot be read ({error})."),
            };
        }
        "propose_flow" => return propose_flow(env, scope, &args, suggested).await,
        "read_dashboard" => {
            let Some(id) = scope
                .strip_prefix("dashboard:")
                .and_then(|id| irori_types::DashboardId::try_from(id.to_owned()).ok())
            else {
                return "read_dashboard is only for one dashboard.".to_owned();
            };
            // The draft on the person's screen, when there is one: a change is to that.
            let data = env.db.parent().unwrap_or(env.db);
            if let Some(draft) = crate::server::dashboards::draft_of(data, &id) {
                return format!(
                    "The draft on the person's screen, not saved yet: {}",
                    serde_json::to_string(&draft).unwrap_or_default()
                );
            }
            let config = env.config.dir().await;
            return match crate::server::dashboards::one(&config, &id) {
                Some(saved) => serde_json::to_string(&saved).unwrap_or_default(),
                None => "Nothing is in this dashboard yet: write it from what the person asks."
                    .to_owned(),
            };
        }
        "propose_dashboard" => return propose_dashboard(env, scope, &args, drafted).await,
        "edit_home" => return arrange(env, scope, &args, removals, added).await,
        "read_logs" => {
            let source = args
                .get("source")
                .and_then(|source| source.as_str())
                .unwrap_or("irori");
            let contains = args.get("contains").and_then(|text| text.as_str());
            let lines = match source {
                "irori" => env.log.lines(),
                "model" => ollama::log(env.db.parent().unwrap_or(env.db)),
                other => match other.parse::<ExtensionId>() {
                    Ok(id) if env.core.extensions().contains_key(&id) => env.core.log(&id),
                    _ => {
                        return format!(
                            "there is no log `{other}`. A source is irori, model, or an \
                             extension's id."
                        );
                    }
                },
            };
            return newest(&lines, contains, LOG_ANSWER);
        }
        other => format!("there is no tool `{other}`"),
    };
    fitted(&text, TOOL_ANSWER)
}

/// What a tool found, cut to a size a model can be handed — and saying so when it was cut, so
/// that a list that stops is not read as a list that ended.
fn fitted(text: &str, most: usize) -> String {
    const CUT: &str = "\n(There is more than this; it was cut short here.)";
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let kept: String = text.chars().take(most.saturating_sub(CUT.len())).collect();
    kept + CUT
}

/// The floor a conversation on the Floorplan page is about.
fn floor_of(scope: &str) -> Option<FloorId> {
    scope.strip_prefix("floorplan:")?.parse().ok()
}

/// How many floors and rooms one question may have added.
const MOST_ADDED: usize = 12;

/// How many times the model may reach for a tool in the Floorplan's chat.
const PLAN_ROUNDS: u8 = 4;
/// A dashboard's chat has a few more: a model may call `propose_dashboard` before it has
/// written the page, and each refusal costs a round.
const BOARD_ROUNDS: u8 = 6;

/// One change to how the home is arranged, asked for from the Floorplan's chat.
#[derive(Debug, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum HomeOp {
    AddFloor {
        name: irori_types::Name,
        #[serde(default)]
        level: i8,
    },
    AddArea {
        name: irori_types::Name,
        #[serde(default)]
        floor: Option<FloorId>,
    },
    RemoveFloor {
        floor: FloorId,
    },
    RemoveArea {
        area: irori_types::AreaId,
    },
}

/// Adds floors and rooms the model asked for, and puts to the person the ones it asked to
/// have removed.
///
/// Adding is what Settings does and is held to what Settings is: only an owner, and written to
/// `areas.toml` at once — a room has to exist before its shape can be traced. Removing is not
/// done from here at all. A floor or a room going takes things with it, a model can be wrong
/// about what it was asked, and a picture it was shown can say anything; so the person is
/// asked on the page, and the page removes what they say yes to, as themselves.
async fn arrange(
    env: &Env<'_>,
    scope: &str,
    args: &Value,
    removals: &mut Vec<Removal>,
    added: &mut usize,
) -> String {
    if !env.owner {
        return "Only an owner of the home can add or remove floors and rooms. Nothing was \
                changed."
            .to_owned();
    }
    let ops: Result<Vec<HomeOp>, _> = match args.get("ops") {
        Some(Value::String(text)) => serde_json::from_str(text),
        Some(ops @ Value::Array(_)) => serde_json::from_value(ops.clone()),
        _ => return "edit_home needs ops: a JSON array of changes.".to_owned(),
    };
    let ops = match ops {
        Ok(ops) if ops.len() <= 40 => ops,
        Ok(_) => return "That is more than 40 changes at once. Nothing was changed.".to_owned(),
        Err(error) => {
            return format!("those changes cannot be read: {error}. Nothing was changed.");
        }
    };
    let here = floor_of(scope);
    let mut said = Vec::new();
    let before = *added;
    for op in ops {
        // What is added is written at once and nobody is asked first, so one question only
        // gets so many: a model that misread a plan, or was told to by something written in
        // the picture it was shown, makes a handful of rooms and not a hundred.
        if matches!(op, HomeOp::AddFloor { .. } | HomeOp::AddArea { .. }) {
            if *added >= MOST_ADDED {
                said.push(format!(
                    "No more floors or rooms can be added for this one question ({MOST_ADDED} \
                     is the most). The person can ask again for the rest."
                ));
                continue;
            }
            *added += 1;
        }
        match op {
            HomeOp::AddFloor { name, level } => {
                let made = env
                    .config
                    .edit(env.core, |settings| {
                        let floor = irori_types::Floor {
                            id: irori_core::new_floor_id(&name, &settings.floors),
                            name: name.clone(),
                            level,
                        };
                        settings.floors.push(floor.clone());
                        settings.floors.sort_by(|a, b| a.id.cmp(&b.id));
                        Ok(floor)
                    })
                    .await;
                said.push(match made {
                    Ok(floor) => format!("Added the floor `{}` ({}), saved.", floor.id, floor.name),
                    Err(error) => format!("Could not add the floor {name}: {}.", edit_error(error)),
                });
            }
            HomeOp::AddArea { name, floor } => {
                let floor = floor.or_else(|| here.clone());
                let made = env
                    .config
                    .edit(env.core, |settings| {
                        if let Some(floor) = &floor
                            && settings.floor(floor).is_none()
                        {
                            return Err(crate::config::Refused(format!(
                                "there is no floor `{floor}`"
                            )));
                        }
                        let area = irori_types::Area {
                            id: irori_core::new_area_id(&name, &settings.areas),
                            name: name.clone(),
                            floor_id: floor.clone(),
                        };
                        settings.areas.push(area.clone());
                        settings.areas.sort_by(|a, b| a.id.cmp(&b.id));
                        Ok(area)
                    })
                    .await;
                said.push(match made {
                    Ok(area) => format!(
                        "Added the room `{}` ({}), saved. It can be traced now, by that id.",
                        area.id, area.name
                    ),
                    Err(error) => format!("Could not add the room {name}: {}.", edit_error(error)),
                });
            }
            HomeOp::RemoveFloor { floor } => {
                match env
                    .core
                    .floors()
                    .into_iter()
                    .find(|known| known.id == floor)
                {
                    Some(known) => {
                        removals.push(Removal {
                            kind: "floor",
                            id: known.id.to_string(),
                            name: known.name.to_string(),
                        });
                        said.push(format!(
                            "The person is being asked whether to remove the floor `{floor}`. \
                             It is still there until they say yes."
                        ));
                    }
                    None => said.push(format!("There is no floor `{floor}`.")),
                }
            }
            HomeOp::RemoveArea { area } => {
                // whole-home: removing a room is an owner's
                match env.core.areas().into_iter().find(|known| known.id == area) {
                    Some(known) => {
                        removals.push(Removal {
                            kind: "area",
                            id: known.id.to_string(),
                            name: known.name.to_string(),
                        });
                        said.push(format!(
                            "The person is being asked whether to remove the room `{area}`. It \
                             is still there until they say yes."
                        ));
                    }
                    None => said.push(format!("There is no room `{area}`.")),
                }
            }
        }
    }
    if said.is_empty() {
        return "There were no changes in that. Nothing was changed.".to_owned();
    }
    if *added > before {
        // Unlike a drawing, which Cancel takes away. The person should hear it from the reply.
        said.push(
            "Say plainly that what was added is saved already, and stays even if the drawing \
             is cancelled; it can be removed in Settings."
                .to_owned(),
        );
    }
    said.join("\n")
}

/// Why an edit to the home's own files didn't happen, in words for the model to pass on.
fn edit_error(error: EditError) -> String {
    match error {
        EditError::Refused(why) => why.to_string(),
        EditError::Io(error) => format!("the config directory could not be written ({error})"),
    }
}

/// How many changes one call may ask for. A whole flat is a few dozen walls.
const MOST_CHANGES: usize = 200;

/// Makes the changes a model asked for to the plan the person is editing, and says what the
/// floor reads as afterwards — or why nothing was changed, in words the model can act on.
///
/// Held to what the editor is held to: the changes are made to a copy, the copy has to pass
/// the same check a saved plan does, and a room has to be one the home has. Nothing is written
/// to the config directory from here. The page is sent the plan and keeps it or undoes it.
/// Every entity, a line each: id, name, kind, the shape of its value, its other values by
/// name, and what it reports now. What a helper is made from.
fn entities_brief(env: &Env<'_>) -> String {
    let states: std::collections::BTreeMap<_, _> = env
        .states()
        .into_iter()
        .map(|state| (state.entity_id.clone(), state))
        .collect();
    let mut lines: Vec<String> = env
        .entities()
        .iter()
        .map(|entity| entity_line(entity, &states))
        .collect();
    lines.sort();
    if lines.is_empty() {
        "The home has no entities yet.".to_owned()
    } else {
        lines.join("\n")
    }
}

/// One entity on a line: id, name, kind, the shape of its value, its other values by name,
/// and what it reports now.
fn entity_line(
    entity: &irori_types::Entity,
    states: &std::collections::BTreeMap<EntityId, irori_types::EntityState>,
) -> String {
    let caps = &entity.capabilities;
    let shape = match caps.primary_shape() {
        Some(irori_types::ValueShape::Bool) => "on/off".to_owned(),
        Some(irori_types::ValueShape::Number) => match caps {
            irori_types::Capabilities::Sensor(sensor) => {
                format!(
                    "number{}",
                    sensor
                        .unit
                        .as_deref()
                        .map(|u| format!(" in {u}"))
                        .unwrap_or_default()
                )
            }
            irori_types::Capabilities::Number(number) => {
                format!(
                    "number{}",
                    number
                        .unit
                        .as_deref()
                        .map(|u| format!(" in {u}"))
                        .unwrap_or_default()
                )
            }
            _ => "number".to_owned(),
        },
        Some(irori_types::ValueShape::Text) => match caps.text_options() {
            Some(options) => format!("text: one of {}", options.join(", ")),
            None => "text".to_owned(),
        },
        None => "no value".to_owned(),
    };
    let fields: Vec<&str> = caps.fields().iter().map(|field| field.name).collect();
    let now = states
        .get(&entity.id)
        .and_then(|state| state.state.as_ref())
        .map(|state| state.primary().to_json().to_string())
        .unwrap_or_else(|| "unknown".to_owned());
    format!(
        "{} \"{}\" ({}, {shape}{}) now {now}",
        entity.id,
        entity.name,
        entity.id.kind(),
        if fields.is_empty() {
            String::new()
        } else {
            format!("; also {}", fields.join(", "))
        }
    )
}

/// The device a model means by `asked`: its id, its name as the person sees it, or one of its
/// entities' ids. The lists a model reads name devices and entities, not device ids.
fn find_device(env: &Env<'_>, asked: &str) -> Option<irori_types::Device> {
    let asked = asked.trim();
    let devices = env.devices();
    if let Ok(id) = asked.parse::<DeviceId>()
        && let Some(device) = devices.iter().find(|device| device.id == id)
    {
        return Some(device.clone());
    }
    if let Some(device) = devices
        .iter()
        .find(|device| device.name.as_ref().eq_ignore_ascii_case(asked))
    {
        return Some(device.clone());
    }
    let entity: EntityId = asked.parse().ok()?;
    let owner = env
        .entities()
        .into_iter()
        .find(|known| known.id == entity)?
        .device_id?;
    devices.into_iter().find(|device| device.id == owner)
}

/// How large a dashboard's files may be, in all, to be put in its chat's prompt as they are.
/// A larger one is read with `read_dashboard`.
const DASHBOARD_SHOWN: usize = 60_000;
/// The most of a dashboard `read_dashboard` hands a model: what is too large for the prompt, in
/// one answer, up to about 50,000 tokens.
const DASHBOARD_READ: usize = 200_000;

/// The most of a tool's answer a conversation keeps. A dashboard is read whole, as it is
/// written whole; every other answer is a short list or a sentence.
fn most_answer(tool: &str) -> usize {
    if tool == "read_dashboard" {
        DASHBOARD_READ
    } else {
        TOOL_ANSWER
    }
}

/// The dashboard a chat is about as it is now, written as the model is asked to write it.
fn dashboard_now(
    id: &irori_types::DashboardId,
    state: &str,
    saved: &crate::server::dashboards::Saved,
) -> String {
    let mut out = format!(
        "The dashboard `{id}` as it is on the person's screen now ({state}). Its dashboard.toml: \
         {}\n",
        serde_json::to_string(&saved.dashboard).unwrap_or_default()
    );
    let size: usize = saved.files.values().map(String::len).sum();
    if size > DASHBOARD_SHOWN {
        out.push_str(&format!(
            "Its {} files are too large to show here: call read_dashboard to see them.\n",
            saved.files.len()
        ));
        return out;
    }
    for (path, text) in &saved.files {
        out.push_str(&format!("```file:{path}\n{text}"));
        if !text.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("```\n");
    }
    out
}

/// How much of a dashboard chat's prompt the home's entities may take.
const DASHBOARD_HOME: usize = 24_000;

/// The home's entities by room, for a model writing a dashboard, so it needn't look them up:
/// every entity a person would show or press, a line each as [`entity_line`] has it. Those a
/// device keeps for diagnosis or setup are left out.
fn dashboard_home(env: &Env<'_>, cap: usize) -> String {
    let states: std::collections::BTreeMap<_, _> = env
        .states()
        .into_iter()
        .map(|state| (state.entity_id.clone(), state))
        .collect();
    let areas = env.areas();
    let devices = env.devices();
    let mut rooms: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for entity in env.entities() {
        if entity.entity_category.is_some() {
            continue;
        }
        let area = entity.area_id.as_ref().or_else(|| {
            let device = entity.device_id.as_ref()?;
            devices
                .iter()
                .find(|known| &known.id == device)?
                .area_id
                .as_ref()
        });
        let room = area
            .and_then(|id| areas.iter().find(|known| &known.id == id))
            .map_or_else(|| "No room".to_owned(), |area| area.name.to_string());
        rooms
            .entry(room)
            .or_default()
            .push(entity_line(&entity, &states));
    }
    let mut out = String::from(
        "The home's entities, by room: id, name, kind, the shape of its value, its other values, \
         and what it reports now. Use these ids exactly; there is no need to look them up.\n",
    );
    let total: usize = rooms.values().map(Vec::len).sum();
    let mut written = 0usize;
    'rooms: for (room, mut lines) in rooms {
        lines.sort();
        let head = format!("{room}:\n");
        if out.len() + head.len() > cap {
            break;
        }
        out.push_str(&head);
        for line in lines {
            if out.len() + line.len() + 3 > cap {
                break 'rooms;
            }
            out.push_str("- ");
            out.push_str(&line);
            out.push('\n');
            written += 1;
        }
    }
    if total == 0 {
        out.push_str("The home has no entities yet.\n");
    } else if written < total {
        out.push_str(&format!(
            "And {} more, not listed here: `get_device` has a device's entities by its name.\n",
            total - written
        ));
    }
    out
}

/// The helpers there are, from the file that defines them.
async fn helpers_brief(env: &Env<'_>) -> String {
    let helpers = irori_types::ExtensionId::try_from("helpers").expect("a valid extension id");
    let file = env.config.extension_settings(&helpers).await;
    let mut lines = Vec::new();
    for kind in irori_helpers::KINDS {
        let Some(table) = file.get(kind.table).and_then(Value::as_object) else {
            continue;
        };
        for (id, settings) in table {
            let entity = irori_types::ObjectId::try_from(id.as_str())
                .ok()
                .and_then(|object| kind.check(&object, settings).ok())
                .and_then(|entities| entities.into_iter().next())
                .unwrap_or_default();
            lines.push(format!("{} {id} → {entity}: {settings}", kind.table));
        }
    }
    if lines.is_empty() {
        "There are no helpers yet.".to_owned()
    } else {
        lines.join("\n")
    }
}

/// Fills in the helper builder: checks what the model proposed as making it would, and hands
/// it to the page if it would be made. What's wrong goes back to the model, to put right.
async fn propose(env: &Env<'_>, args: &Value, proposed: &mut Option<Value>) -> String {
    let Some(table) = args.get("kind").and_then(Value::as_str) else {
        return "propose_helper needs a kind, as helper_kinds names it.".to_owned();
    };
    let Some(kind) = irori_helpers::HelperKind::of_table(table) else {
        let kinds: Vec<&str> = irori_helpers::KINDS.iter().map(|kind| kind.table).collect();
        return format!(
            "there is no kind `{table}`; there are: {}",
            kinds.join(", ")
        );
    };
    let Some(name) = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
    else {
        return "propose_helper needs a name.".to_owned();
    };
    // Some models send the settings as an object, some as the text of one.
    let settings = match args.get("settings") {
        Some(Value::String(text)) => serde_json::from_str::<Value>(text).unwrap_or(Value::Null),
        Some(other) => other.clone(),
        None => json!({}),
    };
    let Value::Object(mut settings) = settings else {
        return "settings has to be a JSON object, like {\"source\": \"sensor.x\", \"above\": 26}."
            .to_owned();
    };
    settings.insert("name".to_owned(), json!(name));
    let Ok(parsed) = name.parse::<irori_types::Name>() else {
        return format!("`{name}` cannot be a name.");
    };
    let id = irori_core::new_area_id(&parsed, &[]).to_string();
    let Ok(object) = irori_types::ObjectId::try_from(id.as_str()) else {
        return format!("`{name}` cannot be made into an id.");
    };
    let entities = match kind.check(&object, &Value::Object(settings.clone())) {
        Ok(entities) => entities,
        Err(why) => {
            return format!("That would not be made: {why}. Put it right and propose it again.");
        }
    };
    // A source that isn't in the home is said now, rather than found as a problem later.
    let known: std::collections::BTreeSet<String> = env
        .core
        .entities()
        .iter()
        .map(|entity| entity.id.to_string())
        .collect();
    let mut sources: Vec<String> = Vec::new();
    if let Some(source) = settings.get("source").and_then(Value::as_str) {
        sources.push(source.to_owned());
    }
    if let Some(members) = settings.get("members").and_then(Value::as_array) {
        sources.extend(members.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    let missing: Vec<&String> = sources
        .iter()
        .filter(|source| !known.contains(*source))
        .collect();
    if !missing.is_empty() {
        return format!(
            "These are not entities in the home: {}. Pick from list_entities and propose it again.",
            missing
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    settings.remove("name");
    *proposed = Some(json!({
        "kind": kind.table,
        "name": name,
        "settings": settings,
        "entities": entities,
    }));
    format!(
        "The builder is filled in: a {} called \"{name}\", which will be {}. Nothing is made until the person presses Create. Tell them in a sentence what it will do, and that they can change anything before they do.",
        kind.word,
        entities.join(" and ")
    )
}

/// What `flows.propose` answered: the flow to show, and any warnings, or why it was refused.
fn suggested_flow(answer: &Value) -> Result<(Value, Vec<String>), String> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    for problem in answer["problems"].as_array().into_iter().flatten() {
        let message = problem["message"]
            .as_str()
            .unwrap_or("something is wrong")
            .to_owned();
        let line = match problem["node"].as_str() {
            Some(node) => format!("`{node}`: {message}"),
            None => message,
        };
        if problem["severity"] == "warning" {
            warnings.push(line);
        } else {
            errors.push(line);
        }
    }
    if answer["ok"] != true || !errors.is_empty() {
        return Err(if errors.is_empty() {
            "That is not a flow. Put it right and propose it again.".to_owned()
        } else {
            format!(
                "That would not be saved: {}. Put it right and propose it again.",
                errors.join(" ")
            )
        });
    }
    let Some(flow) = answer.get("flow").filter(|flow| flow.is_object()).cloned() else {
        return Err("Automations did not hand back a flow.".to_owned());
    };
    Ok((flow, warnings))
}

/// Writes a draft of the dashboard this chat is about, for the person to look at and save. The
/// dashboard itself is not written.
async fn propose_dashboard(
    env: &Env<'_>,
    scope: &str,
    args: &Value,
    drafted: &mut Option<Value>,
) -> String {
    // Whatever else the call holds, files from an answer that was cut off are not whole: they
    // are never drafted, over a dashboard that is there or not.
    if args.get(CUT_OFF) == Some(&Value::Bool(true)) {
        return "The draft was not shown: your answer reached its length limit and was cut off, \
                so the last file is not whole. Write the files again, shorter: a page that does \
                the same with less CSS, fewer comments and simpler icons. Then call \
                propose_dashboard."
            .to_owned();
    }
    // Some models send an object, some the text of one.
    let object = |name: &str| match args.get(name) {
        Some(Value::String(text)) => serde_json::from_str::<Value>(text).unwrap_or(Value::Null),
        Some(other) => other.clone(),
        None => Value::Null,
    };
    let id = args.get("id").and_then(Value::as_str).unwrap_or_default();
    // A dashboard's own chat drafts that dashboard, whatever id the model gives.
    let id = scope.strip_prefix("dashboard:").unwrap_or(id);
    let Ok(id) = irori_types::DashboardId::try_from(id.to_owned()) else {
        return "propose_dashboard needs an id: lowercase letters, digits and _, like \
                living_room."
            .to_owned();
    };
    if let Some(error) = args.get("dashboard_error").and_then(Value::as_str) {
        return format!(
            "The draft was not shown: the dashboard.toml you wrote cannot be read ({error}). The \
             files you wrote are kept, so do not write them again: call propose_dashboard with \
             the id and `dashboard` as a JSON object only."
        );
    }
    // A new dashboard must not land on one that is saved: Save would replace it. Nor on an
    // extension's, which can't be saved over.
    if scope == NEW_DASHBOARD
        && (crate::server::dashboards::one(&env.config.dir().await, &id).is_some()
            || crate::server::dashboards::packaged::has(env.core, &id))
    {
        return format!("There is already a dashboard `{id}`. Choose another id for the new one.");
    }
    if crate::server::dashboards::packaged::has(env.core, &id) {
        return format!(
            "The dashboard `{id}` comes with an extension, so it cannot be changed. Say so, and \
             that a dashboard of the home's own can be made from the assistant's page."
        );
    }
    // The dashboard of this chat was deleted while the answer ran: it is not brought back.
    if scope.starts_with("dashboard:") {
        let config = env.config.dir().await;
        let data = env.db.parent().unwrap_or(env.db);
        if crate::server::dashboards::one(&config, &id).is_none()
            && crate::server::dashboards::draft_of(data, &id).is_none()
            && !crate::server::dashboards::is_blank(&config, data, &id)
        {
            return format!(
                "The dashboard `{id}` was deleted, so no draft was made. Say so, and that a new \
                 dashboard is started from the assistant's page."
            );
        }
    }
    if object("files").is_null() {
        return "The draft was not shown: it has no files. Write each file in full in your \
                answer, between a line ```file:<path> and a line ```, then call \
                propose_dashboard again."
            .to_owned();
    }
    let data = env.db.parent().unwrap_or(env.db);
    let config = env.config.dir().await;
    let mut dashboard = match dashboard_sent(args.get("dashboard")) {
        Ok(dashboard) => dashboard,
        // Sent, but not readable: said as it is, rather than as missing, which has a model
        // write the whole page again for nothing.
        Err(why) => {
            return format!(
                "The draft was not shown: `dashboard` could not be read ({why}). The files you \
                 wrote are kept, so do not write them again: call propose_dashboard with the \
                 id and `dashboard` as a JSON object only."
            );
        }
    };
    if dashboard.is_null() {
        // Files with no dashboard.toml: a change keeps the one there is.
        let now = crate::server::dashboards::draft_of(data, &id)
            .or_else(|| crate::server::dashboards::one(&config, &id));
        match now {
            Some(now) => dashboard = serde_json::to_value(&now.dashboard).unwrap_or_default(),
            None => {
                let what = if args.get(IRORI_MADE) == Some(&Value::Bool(true)) {
                    "your answer wrote the files but did not call propose_dashboard"
                } else {
                    "the call has no `dashboard`"
                };
                return format!(
                    "The draft was not shown: {what}. The files you wrote are kept, so do not \
                     write them again: call propose_dashboard with the id and `dashboard` \
                     only."
                );
            }
        }
    }
    // Who may open it is the owner's to say, not the model's: what the model sent is dropped
    // before it is read, so it cannot have the draft refused either, and the draft keeps the
    // saved dashboard's people below.
    if let Some(fields) = dashboard.as_object_mut() {
        fields.remove("people");
    }
    let saved = serde_json::from_value::<crate::server::dashboards::Saved>(json!({
        "dashboard": dashboard,
        "files": object("files"),
    }));
    let mut saved = match saved {
        Ok(saved) => saved,
        Err(error) => {
            return format!(
                "That is not a dashboard ({error}). Give dashboard as dashboard.toml's fields \
                 and files as an object from path to text."
            );
        }
    };
    // A draft keeps the saved dashboard's people, none for one never saved, so Save never
    // shares it or stops sharing it.
    saved.dashboard.people = crate::server::dashboards::one(&config, &id)
        .map(|now| now.dashboard.people)
        .unwrap_or_default();
    if let Some(why) = unfit(
        &saved,
        scope == NEW_DASHBOARD || crate::server::dashboards::is_blank(&config, data, &id),
    ) {
        return format!(
            "The draft was not shown: {why} Put it right and call propose_dashboard again. \
             When only `dashboard` changes, leave `files` out: the files you wrote last are \
             kept."
        );
    }
    match crate::server::dashboards::save_draft(data, &id, &saved) {
        Ok(n) => {
            *drafted = Some(json!({ "id": id, "n": n }));
            let ids: Vec<String> = env
                .entities()
                .into_iter()
                .map(|e| e.id.to_string())
                .collect();
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            let unmatched = saved.dashboard.unmatched(&ids);
            let warnings = if unmatched.is_empty() {
                String::new()
            } else {
                format!(
                    " These patterns match no entity in the home: {}.",
                    unmatched.join(", ")
                )
            };
            format!(
                "The page is showing the draft. Nothing is saved until the person presses Save.\
                 {warnings} You have said what you made, so add nothing more unless something \
                 here needs their attention."
            )
        }
        Err(why) => format!("The draft was not shown: {why}. Put it right and propose again."),
    }
}

/// What the assistant's dashboards must have that a hand-written one need not, in a sentence,
/// when one is missing: a name of its own, a glyph for the sidebar, and a button to ask for
/// changes. `first` is whether this is the dashboard's first draft.
fn unfit(saved: &crate::server::dashboards::Saved, first: bool) -> Option<String> {
    let name = saved.dashboard.name.trim();
    if first && name.eq_ignore_ascii_case(crate::server::dashboards::UNNAMED) {
        return Some(
            "Give the dashboard a name of its own, from what the person asked for, not \
             \"Dashboard\"."
                .to_owned(),
        );
    }
    if saved.dashboard.icon.trim().is_empty() {
        return Some(
            "Give the dashboard an `icon`: SVG path data for a line glyph in a 24 by 24 box \
             that says what it is for."
                .to_owned(),
        );
    }
    let asks = saved
        .files
        .values()
        .any(|text| text.contains("data-irori-ask") || text.contains("irori.ask("));
    if !asks {
        return Some(
            "The page has no button to ask for changes. Add a button with the attribute \
             `data-irori-ask`, drawn in the page's own style; irori.js shows it to those who \
             may change the dashboard and opens the chat when it is pressed."
                .to_owned(),
        );
    }
    None
}

/// Fills the canvas in with a new version of the automation this chat is about. The file is
/// not written: the person saves it, or discards it.
async fn propose_flow(
    env: &Env<'_>,
    scope: &str,
    args: &Value,
    suggested: &mut Option<Value>,
) -> String {
    // A new automation has no id yet: the editor names it when it is saved.
    let id = if scope == NEW_AUTOMATION {
        None
    } else {
        match automation_of(scope) {
            Some(id) => Some(id),
            None => return "propose_flow is only for one automation.".to_owned(),
        }
    };
    // Some models send the flow as an object, some as the text of one.
    let flow = match args.get("flow") {
        Some(Value::String(text)) => serde_json::from_str::<Value>(text).unwrap_or(Value::Null),
        Some(other) => other.clone(),
        None => Value::Null,
    };
    if !flow.is_object() {
        return "propose_flow needs flow: the automation as a JSON object.".to_owned();
    }
    let answer =
        match automations_call(env, "flows.propose", json!({ "id": id, "flow": flow })).await {
            Ok(answer) => answer,
            Err(error) => {
                return format!("The suggestion was not checked ({error}). Nothing was changed.");
            }
        };
    match suggested_flow(&answer) {
        Ok((flow, warnings)) => {
            *suggested = Some(flow);
            let warnings = if warnings.is_empty() {
                String::new()
            } else {
                format!(" Warnings: {}.", warnings.join(" "))
            };
            format!(
                "The canvas is showing the suggestion. Nothing is saved until the person presses \
                 Save, and Discard puts the old flow back.{warnings} Tell them in a sentence \
                 what changed."
            )
        }
        Err(why) => format!("{why} Nothing was changed."),
    }
}

fn draw(env: &Env<'_>, scope: &str, args: &Value, drawing: &mut Option<Floorplan>) -> String {
    let (Some(plan), Some(floor)) = (drawing.as_mut(), floor_of(scope)) else {
        return "The plan is not open for editing. Ask the person to press Edit on the Floorplan \
                page, then ask again."
            .to_owned();
    };
    if !env.floors().iter().any(|known| known.id == floor) {
        return format!("there is no floor `{floor}`");
    }
    // The array itself, or the array written out as text: models send either.
    let ops: Result<Vec<PlanOp>, _> = match args.get("ops") {
        Some(Value::String(text)) => serde_json::from_str(text),
        Some(ops @ Value::Array(_)) => serde_json::from_value(ops.clone()),
        _ => return "edit_floorplan needs ops: a JSON array of changes.".to_owned(),
    };
    let ops = match ops {
        Ok(ops) => ops,
        Err(error) => {
            return format!("those changes cannot be read: {error}. Nothing was changed.");
        }
    };
    if ops.is_empty() {
        return "There were no changes in that. Nothing was changed.".to_owned();
    }
    if ops.len() > MOST_CHANGES {
        return format!("That is more than {MOST_CHANGES} changes at once. Nothing was changed.");
    }
    let areas = env.areas();
    for op in &ops {
        if let PlanOp::TraceArea { area, .. } = op
            && !areas.iter().any(|known| &known.id == area)
        {
            let known = areas
                .iter()
                .map(|area| format!("`{}` ({})", area.id, area.name))
                .collect::<Vec<_>>()
                .join(", ");
            return format!(
                "there is no room `{area}`, and rooms are made in Settings, not here. The rooms \
                 are: {known}. Nothing was changed."
            );
        }
    }
    let mut next = plan.clone();
    let made = next
        .level_mut(&floor)
        .apply(&ops)
        .and_then(|()| next.check());
    if let Err(why) = made {
        return format!("{why}. Nothing was changed.");
    }
    *plan = next;
    format!(
        "Done, and showing on the person's plan. It is not saved until they press Save.\n{}",
        plan_brief(env, plan, &floor)
    )
}

/// One floor as it is drawn, in words: its walls by number, the rooms traced on it and the
/// ones that aren't yet, and where each device stands.
fn plan_brief(env: &Env<'_>, plan: &Floorplan, floor: &FloorId) -> String {
    let floors = env.floors();
    let areas = env.areas();
    let devices = env.devices();
    let name = floors
        .iter()
        .find(|known| &known.id == floor)
        .map(|known| known.name.to_string());
    let Some(name) = name else {
        return format!("there is no floor `{floor}`\n");
    };
    let nothing = Level::default();
    let level = plan.level(floor).unwrap_or(&nothing);
    let at = |point: irori_types::Point| format!("[{},{}]", point.x, point.y);
    let room = |id: &irori_types::AreaId| {
        areas.iter().find(|area| &area.id == id).map_or_else(
            || format!("`{id}`"),
            |area| format!("`{id}` ({})", area.name),
        )
    };
    let mut text = format!(
        "The floor `{floor}` ({name}) as drawn. Whole centimetres; x runs right and y runs down \
         the page.\n"
    );
    if level.walls.is_empty() {
        text.push_str("No walls are drawn.\n");
    } else {
        text.push_str("Walls:\n");
    }
    for (index, wall) in level.walls.iter().enumerate() {
        text.push_str(&format!(
            "{}. {} to {}, {:.0} cm long, {} cm thick",
            index + 1,
            at(wall.from),
            at(wall.to),
            wall.length(),
            wall.thickness
        ));
        for (hole, opening) in wall.openings.iter().enumerate() {
            text.push_str(&format!(
                "; opening {}: {} at {}, {} wide",
                hole + 1,
                opening.kind.label().to_lowercase(),
                opening.at,
                opening.width
            ));
            if let Some(sensor) = &opening.sensor {
                text.push_str(&format!(", follows {sensor}"));
            }
        }
        text.push('\n');
    }
    if !level.areas.is_empty() {
        text.push_str("Rooms traced:\n");
    }
    for placed in &level.areas {
        let corners = placed
            .points
            .iter()
            .map(|point| at(*point))
            .collect::<Vec<_>>()
            .join(" ");
        text.push_str(&format!(
            "- {}: {corners}, {}\n",
            room(&placed.area),
            placed.shade().name()
        ));
    }
    // The rooms a drawing of this floor could still be given: the ones on it, and the ones
    // nobody has put on a floor at all.
    let untraced: Vec<String> = areas
        .iter()
        .filter(|area| area.floor_id.is_none() || area.floor_id.as_ref() == Some(floor))
        .filter(|area| !level.areas.iter().any(|placed| placed.area == area.id))
        .map(|area| room(&area.id))
        .collect();
    if !untraced.is_empty() {
        text.push_str(&format!("Rooms not traced yet: {}\n", untraced.join(", ")));
    }
    if !level.devices.is_empty() {
        text.push_str("Devices placed:\n");
    }
    for placed in &level.devices {
        let Some(marked) = placed.marked() else {
            continue;
        };
        let known = devices
            .iter()
            .find(|device| placed.is_device(&device.id))
            .map_or_else(String::new, |device| format!(" ({})", device.name));
        let copy = if placed.copy { ", a copy" } else { "" };
        let standing = level
            .areas
            .iter()
            .find(|area| area.contains(placed.at))
            .map_or_else(String::new, |area| {
                format!(", standing in {}", room(&area.area))
            });
        text.push_str(&format!(
            "- `{marked}`{known} at {}{standing}{copy}\n",
            at(placed.at)
        ));
    }
    text
}

fn automations_extension() -> ExtensionId {
    ExtensionId::try_from("automations").expect("automations is an extension id")
}

/// Whether only an owner may hold the conversation: Settings and the helper builder are how the
/// home is set up, and dashboards are drafted by an owner, from what every dashboard holds.
pub fn owners_only(scope: &str) -> bool {
    matches!(scope, "settings" | "helpers") || writes_dashboard(scope)
}

/// Whether a conversation may draft a dashboard: one being made, or one that is saved.
fn writes_dashboard(scope: &str) -> bool {
    scope == NEW_DASHBOARD || scope.starts_with("dashboard:")
}

/// Whether the conversation may suggest a flow for the canvas: a saved automation's, or a new one's.
fn writes_flow(scope: &str) -> bool {
    scope == NEW_AUTOMATION || scope.starts_with("automation:")
}

/// The id of the automation a conversation is about, when it is about one.
fn automation_of(scope: &str) -> Option<&str> {
    scope
        .strip_prefix("automation:")
        .filter(|id| !id.is_empty())
}

/// Asks the Automations engine. The core does not read a flow file.
async fn automations_call(env: &Env<'_>, method: &str, params: Value) -> Result<Value, String> {
    env.core
        .app_request(
            &automations_extension(),
            method.to_owned(),
            params,
            env.caller(),
        )
        .await
        .map_err(|error| match error {
            irori_core::AppRequestError::NotRunning(_) => {
                "the Automations extension is not installed, or is not running".to_owned()
            }
            other => other.to_string(),
        })
}

/// One automation written out by the Automations extension, in at most `budget` characters.
async fn automation_brief(env: &Env<'_>, id: &str, budget: usize) -> String {
    match env
        .core
        .app_request(
            &automations_extension(),
            "flow.brief".to_owned(),
            json!({ "id": id, "budget": budget }),
            env.caller(),
        )
        .await
    {
        Ok(value) => value["text"].as_str().unwrap_or("").to_owned(),
        Err(error) => format!("Automations is not available ({error})."),
    }
}

/// Every automation in a line, as the Automations extension lists them, or why it can't be
/// asked. The core never opens a flow file: this is the list its page shows.
async fn automations(env: &Env<'_>) -> Result<Vec<AutomationLine>, String> {
    let listed = env
        .core
        .app_request(
            &automations_extension(),
            "flows.list".to_owned(),
            json!({}),
            env.caller(),
        )
        .await
        .map_err(|error| match error {
            irori_core::AppRequestError::NotRunning(_) => {
                "the Automations extension is not installed, or is not running".to_owned()
            }
            other => other.to_string(),
        })?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    Ok(listed["flows"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|flow| automation_line(flow, now))
        .collect())
}

/// One row of the Automations extension's list, in words. `now` is seconds since 1970.
fn automation_line(flow: &Value, now: u64) -> AutomationLine {
    let text = |value: &Value| value.as_str().unwrap_or("").to_owned();
    let count = |value: &Value| usize::try_from(value.as_u64().unwrap_or(0)).unwrap_or(0);
    let state = match flow["state"].as_str() {
        Some("armed") => "on".to_owned(),
        Some("disabled") => "turned off".to_owned(),
        _ => format!("cannot run: {}", text(&flow["reason"])),
    };
    let last = &flow["last_run"];
    let last_run = last.is_object().then(|| {
        let when = last["started_at"]
            .as_str()
            .and_then(|at| at.parse::<irori_types::Timestamp>().ok())
            .map(|at| u64::try_from(at.as_jiff().as_second()).unwrap_or(0))
            .map(|at| format!(" {} ago", lasted(now.saturating_sub(at))))
            .unwrap_or_default();
        let summary = text(&last["summary"]);
        format!(
            "{}{when}{}{}",
            text(&last["outcome"]),
            if last["test"].is_null() {
                ""
            } else {
                ", as a test"
            },
            if summary.is_empty() {
                String::new()
            } else {
                format!(" ({summary})")
            },
        )
    });
    AutomationLine {
        name: text(&flow["name"]),
        id: text(&flow["id"]),
        state,
        problems: count(&flow["problems"]),
        last_run,
        near_misses: count(&flow["near_misses"]),
    }
}

/// The newest of `lines` that contain `contains`, oldest first, in at most `most` characters.
fn newest(lines: &[String], contains: Option<&str>, most: usize) -> String {
    let wanted = contains
        .map(str::to_lowercase)
        .filter(|text| !text.is_empty());
    let matching: Vec<&String> = lines
        .iter()
        .filter(|line| {
            wanted
                .as_ref()
                .is_none_or(|wanted| line.to_lowercase().contains(wanted))
        })
        .collect();
    let mut kept = Vec::new();
    let mut size = 0usize;
    // From the newest back, and no further than the first that doesn't fit: what is handed
    // over is the end of the log with nothing missing from the middle of it.
    for line in matching.iter().rev() {
        let line: String = line.chars().take(400).collect();
        if size + line.len() + 1 > most {
            break;
        }
        size += line.len() + 1;
        kept.push(line);
    }
    let left_out = matching.len() - kept.len();
    if kept.is_empty() && left_out > 0 {
        return "The newest line of that log is too long to show.".to_owned();
    }
    if kept.is_empty() {
        return match contains {
            Some(text) => format!("No line in that log contains `{text}`."),
            None => "That log is empty.".to_owned(),
        };
    }
    kept.reverse();
    let mut text = String::new();
    if left_out > 0 {
        text.push_str(&format!("({left_out} older lines not shown.)\n"));
    }
    text.push_str(&kept.join("\n"));
    text
}

/// Whether a log line is an error (`Some(true)`), a warning (`Some(false)`), or neither: by
/// the word in it, whoever wrote the line, the way the Logs window reads it.
fn trouble(line: &str) -> Option<bool> {
    let upper = line.to_uppercase();
    let has = |word: &str| {
        upper.match_indices(word).any(|(at, _)| {
            let before = upper[..at].chars().next_back();
            let after = upper[at + word.len()..].chars().next();
            !before.is_some_and(char::is_alphabetic) && !after.is_some_and(char::is_alphabetic)
        })
    };
    if has("ERROR") {
        Some(true)
    } else if has("WARNING") || has("WARN") {
        Some(false)
    } else {
        None
    }
}

/// Everything the Settings page holds, for [`settings_brief`]. `status` is the assistant's own.
async fn settings_picture(env: &Env<'_>, status: &Status) -> SettingsPicture {
    // The database's own path, as the System row reads it: that is what sizes the database.
    // Off the async runtime: reading the machine looks at every disk and process.
    let database = env.db.to_owned();
    let host = tokio::task::spawn_blocking(move || crate::host_info::read(&database))
        .await
        .unwrap_or_else(|_| crate::host_info::read(env.db));
    let mut system = vec![format!("Irori {}.", crate::build_info::VERSION)];
    system.push(format!(
        "It runs on {}{} {} ({}), which has been up {}.",
        host.host
            .as_ref()
            .map(|name| format!("\"{name}\", "))
            .unwrap_or_default(),
        host.os,
        host.os_version,
        host.arch,
        lasted(host.uptime_secs),
    ));
    system.push(format!(
        "Processor: {}, {} cores. Load over 1, 5 and 15 minutes: {:.2}, {:.2}, {:.2}.",
        host.cpu, host.cpu_cores, host.load_average[0], host.load_average[1], host.load_average[2]
    ));
    system.push(format!(
        "Memory: {} used of {}; Irori itself holds {}.",
        bytes(host.memory_used),
        bytes(host.memory_total),
        bytes(host.process_memory)
    ));
    system.push(format!(
        "Disk holding Irori's data ({}): {} free of {}. The database is {}.",
        host.data_dir,
        bytes(host.disk.available),
        bytes(host.disk.total),
        bytes(host.database_bytes)
    ));

    let mut assistant = vec![match status.mode {
        Mode::Off => "The assistant is off.".to_owned(),
        Mode::Local => format!(
            "A model on this machine answers: {}, with a context of {} tokens. {}",
            status.local_tag, status.context, status.detail
        ),
        Mode::Cloud => format!(
            "A cloud model answers: {} at {}.",
            status.cloud_model, status.base_url
        ),
        Mode::Subscription => format!(
            "Claude answers through Claude Code on this machine, signed in to the person's own \
             subscription. {}",
            status.detail
        ),
    }];
    if status.connections.len() > 1 {
        let names: Vec<&str> = status
            .connections
            .iter()
            .map(|one| match one.id {
                Mode::Local => "a model on this machine",
                Mode::Cloud => "a cloud model",
                _ => "Claude through a subscription",
            })
            .collect();
        assistant.push(format!(
            "A chat can use any of these set-up connections: {}.",
            names.join(", ")
        ));
    }
    assistant.push(format!(
        "A cloud API key is {}. The key itself is never shown.",
        if status.credential == "set" {
            "saved"
        } else {
            "not saved"
        }
    ));
    assistant.push(if status.instructions.is_empty() {
        "It has no standing instructions.".to_owned()
    } else {
        format!(
            "It has standing instructions, {} characters of them.",
            status.instructions.chars().count()
        )
    });
    assistant.push(format!(
        "Ollama on this machine is {}{}.",
        status.ollama,
        if status.managed {
            ", installed by Irori"
        } else {
            ""
        }
    ));
    if !status.pulled.is_empty() {
        assistant.push(format!(
            "Models downloaded to this machine: {}.",
            status
                .pulled
                .iter()
                .map(|model| format!(
                    "{} ({}{})",
                    model.name,
                    bytes(model.size),
                    if model.loaded { ", loaded" } else { "" }
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    // whole-home: the Settings chat is an owner's
    let mut floors = env.core.floors();
    floors.sort_by_key(|floor| floor.level);
    // whole-home: the Settings chat is an owner's
    let devices = env.core.devices();
    let named = |area: Option<&irori_types::AreaId>| -> Vec<String> {
        devices
            .iter()
            .filter(|device| device.area_id.as_ref() == area)
            .map(|device| device.name.to_string())
            .collect()
    };
    let mut places: Vec<Place> = env
        .core
        .areas()
        .iter()
        .map(|area| Place {
            floor: area
                .floor_id
                .as_ref()
                .and_then(|id| floors.iter().find(|floor| &floor.id == id))
                .map(|floor| floor.name.to_string())
                .unwrap_or_default(),
            area: area.name.to_string(),
            devices: named(Some(&area.id)),
        })
        .collect();
    let loose = named(None);
    if !loose.is_empty() {
        places.push(Place {
            floor: String::new(),
            area: String::new(),
            devices: loose,
        });
    }

    let mut extensions = Vec::new();
    for (id, overview) in env.core.extensions() {
        let info = overview.info.as_ref();
        let schema = info.and_then(|info| info.config_schema.as_ref());
        // Only what the extension's own schema names and doesn't mark as a secret: the same
        // rule the Extensions page reads by.
        let settings = env
            .config
            .extension_settings(&id)
            .await
            .into_iter()
            .filter(|(key, _)| {
                schema.is_some_and(|schema| {
                    schema
                        .get("properties")
                        .and_then(|properties| properties.get(key.as_str()))
                        .is_some_and(|field| !crate::server::is_write_only(field, schema))
                })
            })
            .map(|(key, value)| (key, value.to_string()))
            .collect();
        extensions.push(ExtensionLine {
            name: info.map_or_else(|| id.to_string(), |info| format!("{} (`{id}`)", info.name)),
            version: info
                .map(|info| info.version.to_string())
                .unwrap_or_default(),
            state: match &overview.status {
                irori_core::ExtensionStatus::Disabled => "disabled".to_owned(),
                irori_core::ExtensionStatus::Starting => "starting".to_owned(),
                irori_core::ExtensionStatus::Running => "running".to_owned(),
                irori_core::ExtensionStatus::Degraded { reason } => {
                    format!("running with trouble: {reason}")
                }
                irori_core::ExtensionStatus::Failed { reason, .. } => format!("failed: {reason}"),
                irori_core::ExtensionStatus::NeedsSetup { missing } => {
                    format!("needs setting up; missing {}", missing.join(", "))
                }
                irori_core::ExtensionStatus::Waiting { reason } => reason.clone(),
            },
            settings,
        });
    }

    let lines = env.log.lines();
    let weights: Vec<Option<bool>> = lines.iter().map(|line| trouble(line)).collect();
    SettingsPicture {
        system,
        assistant,
        floors: floors.iter().map(|floor| floor.name.to_string()).collect(),
        places,
        extensions,
        log_counts: (
            lines.len(),
            weights
                .iter()
                .filter(|weight| **weight == Some(false))
                .count(),
            weights
                .iter()
                .filter(|weight| **weight == Some(true))
                .count(),
        ),
        log_tail: lines
            .iter()
            .zip(&weights)
            .filter(|(_, weight)| weight.is_some())
            .map(|(line, _)| line.clone())
            .collect(),
    }
}

/// Seconds as a person says them: `3 days`, `5 hours`, `12 minutes`.
fn lasted(seconds: u64) -> String {
    let (n, what) = match seconds {
        86_400.. => (seconds / 86_400, "day"),
        3_600.. => (seconds / 3_600, "hour"),
        _ => (seconds / 60, "minute"),
    };
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// What the model reads before the conversation: who it is, what the person asked it to keep
/// to, and the picture of what `scope` is about. Every model, on this machine or in the cloud,
/// is handed the same.
async fn system_prompt(
    env: &Env<'_>,
    scope: &str,
    status: &Status,
    // The plan the person is editing, when the conversation is the Floorplan page's and they
    // are.
    drawing: Option<&Floorplan>,
    // Why the plan they are editing can't be drawn on as it stands, when it can't.
    unsound: Option<&str>,
) -> Result<String, String> {
    // The standing instructions are the owner's, who may name things a person with rooms has no
    // room for: they go to the owner's questions and nobody else's.
    let instructions = if env.owner {
        status.instructions.as_str()
    } else {
        ""
    };
    let mut prompt = String::from(
        "You are Irori's assistant. Talk about this home in plain words. \
         You can read devices and recent values. You cannot change them. \
         Keep answers short. Put every value or state you report in backticks, like `on` or \
         `21.5 °C`, and use **bold** for a device's name. Short lists are fine.\n",
    );
    if !instructions.is_empty() {
        prompt.push_str(&format!(
            "The person has left you these standing instructions. Keep to them in every \
             answer:\n{instructions}\n\n"
        ));
    }
    if scope == "general" && !env.owner {
        // Somebody who is not an owner is told about their own rooms and their own
        // automations, and not about how the home is set up.
        prompt.push_str(
            "Below are the devices in this person's rooms and their own automations, so you \
             can answer about those. That is all of the home they have: if they ask about \
             anything else, say you cannot see it. Never guess at what is not written here.\n",
        );
        prompt.push_str(
            "Tools read more than is pasted here: `list_automations` and `get_automation` \
             for an automation's logic, its last run, and what is wrong with it.\n",
        );

        prompt.push_str(&home_brief(&lines(env, None), HOME_CAP));
        prompt.push_str(&automations_brief(
            automations(env).await.as_deref().map_err(String::as_str),
            GENERAL_AUTOMATIONS,
        ));
        return Ok(prompt);
    }
    if scope == "general" {
        prompt.push_str(
            "Below the home are Irori itself (the machine, its settings, extensions and log) \
             and the home's automations, so you can answer about those too.\n",
        );
        prompt.push_str(
            "Tools read more than is pasted here: `read_settings` and `read_logs` for \
             Irori itself, `list_automations` and `get_automation` for an automation's \
             logic, its last run, and what is wrong with it.\n",
        );

        prompt.push_str(&home_brief(&lines(env, None), HOME_CAP));
        prompt.push_str(&settings_brief(
            &settings_picture(env, status).await,
            GENERAL_SETTINGS,
            false,
        ));
        prompt.push_str(&automations_brief(
            automations(env).await.as_deref().map_err(String::as_str),
            GENERAL_AUTOMATIONS,
        ));
        return Ok(prompt);
    }
    // Helpers, Settings and dashboards are an owner's.
    if owners_only(scope) && !env.owner {
        return Err("the conversation does not exist".into());
    }
    if scope == "helpers" {
        prompt.push_str(
            "The person is in Irori's helper builder, making a helper: a value Irori keeps \
             itself, or one it works out from other entities. Help them choose the right kind \
             and its settings for what they describe. Use `list_entities` to find the entities \
             to use, by their exact ids, and `helper_kinds` for what each kind does. When you \
             know what to make, call `propose_helper`: it fills in the builder for them to look \
             over and make. Never say a helper has been made; they make it with Create. If \
             what they ask for needs something a helper cannot do, say so, and suggest the \
             nearest one, or an automation.\n",
        );
        return Ok(prompt);
    }
    if scope == "settings" {
        prompt.push_str(
            "When the person asks what went wrong, read the log lines and say what they mean \
             in plain words, quoting the line that shows it. Where a setting should change, say \
             which row of Settings it is under.\n",
        );
        prompt.push_str(
            "The tool `read_logs` reads more of a log than is pasted here, and an \
             extension's own output.\n",
        );

        prompt.push_str(&settings_brief(
            &settings_picture(env, status).await,
            SETTINGS_BRIEF,
            true,
        ));
        return Ok(prompt);
    }
    if let Some(id) = scope.strip_prefix("device:") {
        let id: DeviceId = id
            .parse()
            .map_err(|_| format!("there is no device `{id}`"))?;
        let device = env
            .devices()
            .into_iter()
            .find(|device| device.id == id)
            .ok_or_else(|| format!("there is no device `{id}`"))?;
        let area = device
            .area_id
            .as_ref()
            .and_then(|area| env.areas().into_iter().find(|known| &known.id == area))
            .map(|area| area.name.to_string())
            .unwrap_or_default();
        prompt.push_str(&device_brief(
            device.name.as_ref(),
            &area,
            &lines(env, Some(&device.id)),
        ));
        return Ok(prompt);
    }
    if scope == NEW_DASHBOARD || scope.starts_with("dashboard:") {
        let home = dashboard_home(env, DASHBOARD_HOME);
        let fresh = match scope
            .strip_prefix("dashboard:")
            .and_then(|id| irori_types::DashboardId::try_from(id.to_owned()).ok())
        {
            Some(id) => crate::server::dashboards::is_blank(
                &env.config.dir().await,
                env.db.parent().unwrap_or(env.db),
                &id,
            ),
            None => false,
        };
        let now = match scope
            .strip_prefix("dashboard:")
            .and_then(|id| irori_types::DashboardId::try_from(id.to_owned()).ok())
        {
            Some(id) if !fresh => {
                let data = env.db.parent().unwrap_or(env.db);
                let draft = crate::server::dashboards::draft_of(data, &id);
                let shown = match draft {
                    Some(draft) => Some(("not saved yet", draft)),
                    None => crate::server::dashboards::one(&env.config.dir().await, &id)
                        .map(|saved| ("saved", saved)),
                };
                shown.map(|(state, saved)| dashboard_now(&id, state, &saved))
            }
            // A new one is told the names already taken, so its own is not one of them.
            _ => {
                let taken: Vec<String> = crate::server::dashboards::all(&env.config.dir().await)
                    .into_iter()
                    .map(|(_, dashboard)| dashboard.name)
                    .collect();
                (!taken.is_empty()).then(|| {
                    format!(
                        "Names other dashboards already have, so not to use: {}.\n",
                        taken.join(", ")
                    )
                })
            }
        };
        prompt.push_str(&dashboard_brief(scope, fresh, &home, now.as_deref()));
        return Ok(prompt);
    }
    if scope == NEW_AUTOMATION {
        prompt.push_str(
            "The person is making a new automation in the editor and has not saved anything. \
             Ask what they want only if you cannot tell. Look up the devices with \
             `list_devices`, then call `propose_flow` with the whole flow: an id of your \
             choosing is fine, the editor names it from its title when they save. Use only \
             entities the home has.\n",
        );
        prompt.push_str(FLOW_GRAMMAR);

        return Ok(prompt);
    }
    if let Some(id) = scope.strip_prefix("automation:") {
        let brief = automation_brief(env, id, AUTOMATION_BRIEF).await;
        prompt.push_str(
            "The person is asking about one automation. Below are its logic, the current value \
             of every entity it reads or acts on, its last run, and what is wrong with it. \
             Answer from those.\n\
             To say what would happen now, walk the logic from the trigger using the current \
             values, and name the check that decides it and the value it saw.\n\
             To say why a run did not do something, follow the last run's steps and name the \
             step where it stopped or turned away, with the value read there.\n\
             For a problem, name the step, say what is wrong with it, and say what to change \
             in the automation's editor to fix it. If nothing here answers the question, say \
             so.\n",
        );
        prompt.push_str(FLOW_GRAMMAR);

        prompt.push_str(&brief);
        return Ok(prompt);
    }
    if let Some(floor) = floor_of(scope) {
        prompt.push_str(
            "The person is on the Floorplan page, looking at one floor of the home as a drawing. \
             Below is that floor as it is drawn, then the home's devices and its automations, \
             so you can answer about the rooms, what is in them, and what acts on them. A room \
             4 m by 3 m is 400 by 300; up the page is smaller y.\n",
        );
        match drawing.is_some() {
            _ if unsound.is_some() => prompt.push_str(&format!(
                "The person is editing the plan, but you cannot draw on it as it stands: {}. \
                 If you are asked to draw, say that needs putting right first, and what it \
                 is. What is described below is the plan as it was last saved.\n",
                unsound.unwrap_or_default()
            )),
            true => prompt.push_str(
                "Here you may draw on the plan with `edit_floorplan`, whether or not the \
                 person has pressed Edit — drawing opens the plan for editing if it was not: walls, doors, windows, and the outlines of rooms the home \
                 already has. Put everything a request needs into one call. Draw a room as \
                 walls that share their corners exactly, and trace the room on those same \
                 corners. When the person does not say where, draw beside what is there, not \
                 over it, and say where you put it. What you draw shows on their plan at once \
                 as one step they can undo, and is saved only when they press Save: say so in \
                 a few words. You cannot move devices.\n\
                 With `edit_home` you may add floors and rooms, which are saved at once, not \
                 with the drawing: make a room before tracing it, then trace it by the id you \
                 are given back. Add only what the person asked for or what the plan they \
                 attached shows. You may also ask for a floor or a room to be removed, only \
                 when the person plainly asked for that; they are then asked to confirm on \
                 the page, and nothing is removed until they do, so say that it is waiting on \
                 them. Only an owner of the home can do either.\n",
            ),
            false => prompt.push_str(
                "You cannot draw on the plan now. If you are asked to, say the person needs to \
                 press Edit on this page first.\n",
            ),
        }
        prompt.push_str(
            "Tools read more than is pasted here: `read_floorplan` for this floor again or \
             another one, `list_automations` and `get_automation` for an automation's \
             logic.\n",
        );

        let plan = drawing.cloned().unwrap_or_else(|| env.floorplan());
        let brief = plan_brief(env, &plan, &floor);
        prompt.extend(brief.chars().take(PLAN_BRIEF));
        prompt.push('\n');
        prompt.push_str(&home_brief(&lines(env, None), HOME_CAP));
        prompt.push_str(&automations_brief(
            automations(env).await.as_deref().map_err(String::as_str),
            GENERAL_AUTOMATIONS,
        ));
        return Ok(prompt);
    }
    Err("the conversation does not exist".into())
}

fn lines(env: &Env<'_>, only: Option<&DeviceId>) -> Vec<BriefLine> {
    let devices = env.devices();
    let areas = env.areas();
    let floors = env.floors();
    let entities = env.entities();
    let states = env.states();
    let mut lines = Vec::new();
    for device in &devices {
        if only.is_some_and(|id| &device.id != id) {
            continue;
        }
        let area = device
            .area_id
            .as_ref()
            .and_then(|id| areas.iter().find(|area| &area.id == id));
        let floor = area
            .and_then(|area| area.floor_id.as_ref())
            .and_then(|id| floors.iter().find(|floor| &floor.id == id))
            .map(|floor| floor.name.to_string())
            .unwrap_or_default();
        let area = area.map(|area| area.name.to_string()).unwrap_or_default();
        let mut any = false;
        for entity in entities
            .iter()
            .filter(|entity| entity.device_id.as_ref() == Some(&device.id))
        {
            any = true;
            let value = states
                .iter()
                .find(|state| state.entity_id == entity.id)
                .map(shown)
                .unwrap_or_else(|| "unknown".to_owned());
            lines.push(BriefLine {
                floor: floor.clone(),
                area: area.clone(),
                name: device.name.to_string(),
                entity: entity.id.to_string(),
                value,
            });
        }
        if !any {
            lines.push(BriefLine {
                floor,
                area,
                name: device.name.to_string(),
                entity: device.id.to_string(),
                value: "no entities yet".into(),
            });
        }
    }
    lines
}

fn shown(state: &EntityState) -> String {
    if state.availability == Availability::Unavailable {
        return "unavailable".to_owned();
    }
    match &state.state {
        None => "unknown".to_owned(),
        Some(value) => {
            let text = serde_json::to_string(value).unwrap_or_else(|_| "unknown".to_owned());
            text.chars().take(160).collect()
        }
    }
}

struct RemoteModel {
    name: String,
    size: u64,
}

async fn tags() -> Result<Vec<RemoteModel>, ()> {
    let response = client()
        .get(format!("{OLLAMA}/api/tags"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .map_err(|_| ())?;
    if !response.status().is_success() {
        return Err(());
    }
    let value: Value = response.json().await.map_err(|_| ())?;
    let Some(models) = value.get("models").and_then(|models| models.as_array()) else {
        return Ok(Vec::new());
    };
    Ok(models
        .iter()
        .filter_map(|model| {
            Some(RemoteModel {
                name: model.get("name")?.as_str()?.to_owned(),
                size: model.get("size")?.as_u64()?,
            })
        })
        .collect())
}

/// The names of the models Ollama has in memory right now.
async fn loaded() -> Vec<String> {
    let Ok(response) = client()
        .get(format!("{OLLAMA}/api/ps"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
    else {
        return Vec::new();
    };
    let Ok(value) = response.json::<Value>().await else {
        return Vec::new();
    };
    value["models"]
        .as_array()
        .map(|models| {
            models
                .iter()
                .filter_map(|model| model["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// What a model says of itself that Irori goes by.
#[derive(Debug, Clone, Default)]
struct Described {
    /// The effort levels it thinks at.
    efforts: Vec<String>,
    /// The numbers that decide how much memory its context takes.
    shape: Option<Shape>,
    /// The most context it was made for, in tokens.
    context_most: Option<u64>,
}

/// A model's own description. Asked of Ollama once per download and remembered: a model's
/// shape does not change.
async fn described(model: &RemoteModel) -> Described {
    static KNOWN: std::sync::Mutex<Vec<(String, u64, Described)>> =
        std::sync::Mutex::new(Vec::new());
    let known = |name: &str, size: u64| {
        KNOWN.lock().ok().and_then(|known| {
            known
                .iter()
                .find(|(n, s, _)| n == name && *s == size)
                .map(|(_, _, described)| described.clone())
        })
    };
    if let Some(described) = known(&model.name, model.size) {
        return described;
    }
    // Not remembered unless it really is the model's description: Ollama may only have been
    // slow to answer, or busy loading and answering with an error.
    let Some(value) = show(&model.name).await else {
        return Described::default();
    };
    let info = &value["model_info"];
    let Some(family) = info["general.architecture"].as_str() else {
        return Described::default();
    };
    let number = |key: &str| info[format!("{family}.{key}")].as_u64();
    let shape = || {
        let layers = number("block_count")?;
        let heads = number("attention.head_count")?;
        let kv_heads = number("attention.head_count_kv").unwrap_or(heads);
        // A model that doesn't say how long a head's key is splits its width evenly across
        // them.
        let width = number("embedding_length").and_then(|width| width.checked_div(heads));
        Some(Shape {
            layers,
            kv_heads,
            key_length: number("attention.key_length").or(width)?,
            value_length: number("attention.value_length").or(width)?,
        })
    };
    let described = Described {
        efforts: irori_assist::ollama_efforts(&value),
        shape: shape(),
        context_most: number("context_length"),
    };
    if let Ok(mut known) = KNOWN.lock() {
        known.push((model.name.clone(), model.size, described.clone()));
    }
    described
}

async fn show(name: &str) -> Option<Value> {
    client()
        .post(format!("{OLLAMA}/api/show"))
        .timeout(Duration::from_secs(5))
        .json(&json!({ "model": name }))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn load_file(dir: &Path) -> AssistantFile {
    let path = dir.join("assistant.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => AssistantFile::parse(&text).unwrap_or_else(|error| {
            tracing::error!(file = "assistant.toml", %error, "config file ignored");
            AssistantFile::default()
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => AssistantFile::default(),
        Err(error) => {
            tracing::error!(file = "assistant.toml", %error, "config file ignored");
            AssistantFile::default()
        }
    }
}

fn write_file(dir: &Path, file: &AssistantFile) -> Result<(), String> {
    let text = file.to_toml()?;
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let path = dir.join("assistant.toml");
    let temporary = dir.join("assistant.toml.writing");
    std::fs::write(&temporary, text).map_err(|error| error.to_string())?;
    std::fs::rename(&temporary, &path).map_err(|error| error.to_string())?;
    Ok(())
}

async fn set_key(config: &Config, core: &Core, key: &str) -> Result<(), String> {
    // What the old key was told no longer counts.
    *ANTHROPIC_LEVELS
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    let id = ExtensionId::try_from(ASSISTANT).map_err(|error| error.to_string())?;
    config
        .edit_secrets(core, |secrets| {
            if key.is_empty() {
                secrets.remove(&id, &["api_key".to_owned()]);
            } else {
                secrets
                    .set(&id, &["api_key".to_owned()], key.to_owned())
                    .map_err(|error| crate::config::Refused(error.to_string()))?;
            }
            Ok(())
        })
        .await
        .map_err(|error| match error {
            EditError::Refused(refused) => refused.0,
            EditError::Io(error) => error.to_string(),
        })
}

pub fn check_scope(scope: &str) -> Result<(), String> {
    if matches!(scope, "general" | "settings" | "helpers")
        || scope == NEW_AUTOMATION
        || scope == NEW_DASHBOARD
    {
        return Ok(());
    }
    let Some((kind, id)) = scope.split_once(':') else {
        return Err(
            "a conversation is general, settings, a device, an automation, a floor's plan, or a \
             dashboard"
                .into(),
        );
    };
    let ok = matches!(kind, "device" | "automation" | "floorplan" | "dashboard")
        && !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.');
    if ok {
        Ok(())
    } else {
        Err("the conversation does not exist".into())
    }
}

fn open_db(db: &Path) -> Result<rusqlite::Connection, String> {
    crate::db::connect(db).map_err(|error| error.to_string())
}

fn load_turns(db: &Path, scope: &str) -> Result<Vec<Remembered>, String> {
    let conn = open_db(db)?;
    let mut statement = conn
        .prepare("SELECT role, body FROM assistant_message WHERE scope = ?1 ORDER BY seq")
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([scope], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|error| error.to_string())?;
    let mut turns = Vec::new();
    for row in rows {
        let (role, body) = row.map_err(|error| error.to_string())?;
        let Some(role) = Role::parse(&role) else {
            continue;
        };
        turns.push(Remembered { role, body });
    }
    Ok(turns)
}

fn load_usage(db: &Path, scope: &str) -> Result<Option<Usage>, String> {
    use rusqlite::OptionalExtension as _;
    open_db(db)?
        .query_row(
            "SELECT used, size FROM assistant_usage WHERE scope = ?1",
            [scope],
            |row| {
                // SQLite's integers are signed; a count of tokens never is.
                let count = |n: i64| u64::try_from(n).unwrap_or(0);
                Ok(Usage {
                    used: count(row.get(0)?),
                    size: row.get::<_, Option<i64>>(1)?.map(count),
                })
            },
        )
        .optional()
        .map_err(|error| error.to_string())
}

/// Adds one exchange to `scope` and drops what no longer fits. `used` is how much of the
/// model's context the exchange took, kept beside it for the chat to show.
///
/// The scope is read again here, under the write lock, so an exchange that finished while this
/// one was waiting on the model is kept. Rows that stay keep their `created_at`, which is what
/// [`trim_global`] goes by.
fn store_turns(
    db: &Path,
    scope: &str,
    said: [Remembered; 2],
    used: Option<Usage>,
) -> Result<(), String> {
    let mut conn = open_db(db)?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    let mut seqs = Vec::new();
    let mut turns = Vec::new();
    {
        let mut statement = tx
            .prepare("SELECT seq, role, body FROM assistant_message WHERE scope = ?1 ORDER BY seq")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([scope], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| error.to_string())?;
        for row in rows {
            let (seq, role, body) = row.map_err(|error| error.to_string())?;
            let Some(role) = Role::parse(&role) else {
                continue;
            };
            seqs.push(seq);
            turns.push(Remembered { role, body });
        }
    }
    let had = turns.len();
    let next = seqs.last().map_or(0, |seq| seq + 1);
    let added = said.len();
    for turn in said {
        irori_assist::append_capped(&mut turns, turn);
    }
    // `append_capped` only drops from the front, so what is left is the tail of old and new.
    let dropped = had + added - turns.len();
    match seqs.get(dropped) {
        Some(first_kept) => tx.execute(
            "DELETE FROM assistant_message WHERE scope = ?1 AND seq < ?2",
            (scope, first_kept),
        ),
        None => tx.execute("DELETE FROM assistant_message WHERE scope = ?1", [scope]),
    }
    .map_err(|error| error.to_string())?;
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let kept_old = had.saturating_sub(dropped);
    for (n, turn) in turns[kept_old..].iter().enumerate() {
        tx.execute(
            "INSERT INTO assistant_message (scope, seq, role, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                scope,
                next + n as i64,
                turn.role.as_str(),
                turn.body.as_str(),
                format!("{created:020}"),
            ),
        )
        .map_err(|error| error.to_string())?;
    }
    match used {
        Some(used) => tx.execute(
            "INSERT INTO assistant_usage (scope, used, size) VALUES (?1, ?2, ?3)
             ON CONFLICT (scope) DO UPDATE SET used = excluded.used, size = excluded.size",
            (
                scope,
                i64::try_from(used.used).unwrap_or(i64::MAX),
                used.size
                    .map(|size| i64::try_from(size).unwrap_or(i64::MAX)),
            ),
        ),
        None => tx.execute("DELETE FROM assistant_usage WHERE scope = ?1", [scope]),
    }
    .map_err(|error| error.to_string())?;
    trim_global(&tx)?;
    tx.commit().map_err(|error| error.to_string())?;
    Ok(())
}

fn trim_global(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    loop {
        let total: i64 = tx
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(body)), 0) FROM assistant_message",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        if total <= irori_assist::LIMIT_GLOBAL_BYTES as i64 {
            return Ok(());
        }
        // From the conversation that holds the most, so that one long chat is cut before it
        // pushes out anybody else's.
        let removed = tx
            .execute(
                "DELETE FROM assistant_message WHERE rowid = (
                    SELECT rowid FROM assistant_message
                    WHERE scope = (
                        SELECT scope FROM assistant_message
                        GROUP BY scope ORDER BY SUM(LENGTH(body)) DESC, scope LIMIT 1
                    )
                    ORDER BY created_at, seq LIMIT 1
                 )",
                [],
            )
            .map_err(|error| error.to_string())?;
        if removed == 0 {
            return Ok(());
        }
    }
}

fn scrub(text: &str, key: &str) -> String {
    let text = if key.is_empty() {
        text.to_owned()
    } else {
        text.replace(key, "…")
    };
    text.chars().take(400).collect()
}

fn bytes(n: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if n >= GB {
        format!("{:.1} GB", n as f64 / GB as f64)
    } else if n >= MB {
        format!("{} MB", n / MB)
    } else {
        format!("{n} B")
    }
}

/// Free RAM, for deciding whether a pulled model can be served.
trait MemoryFree {
    fn memory_free(&self) -> u64;
}

impl MemoryFree for crate::host_info::HostView {
    fn memory_free(&self) -> u64 {
        self.memory_total.saturating_sub(self.memory_used)
    }
}

/// A provider's failure, in words a person can act on where Irori knows what it means.
fn explained(error: &str) -> String {
    if error == WENT_QUIET {
        return "The model took too long to start answering and was given up on. A model on a \
                small machine can need minutes just to read the question. Ask again, try a \
                smaller model, or use a cloud model."
            .to_owned();
    }
    if error.contains("signal: killed")
        || error.contains("out of memory")
        || error.contains("process has terminated")
    {
        return "The model was stopped while it was loading, which nearly always means the \
                machine ran out of memory for it. Give the machine (or its container) more \
                memory, or download a smaller model. Ollama's own log is under Settings, \
                Assistant, Model log."
            .to_owned();
    }
    error.to_owned()
}

/// The pieces a turn needs. Split out so the HTTP layer stays thin.
pub struct Turn<'a> {
    pub core: &'a Core,
    pub config: &'a Config,
    pub history: &'a History,
    pub db: &'a Path,
    pub log: &'a syslog::Log,
    /// Whether whoever is asking may change how the home is set up: what adding a floor or a
    /// room from the Floorplan's chat is held to, the same as adding one in Settings.
    pub owner: bool,
    /// Who is asking, when somebody signed in is: the flows the assistant reads and suggests
    /// are theirs (`docs/specs/access.md` §4).
    pub user: Option<irori_types::UserId>,
    /// What they have of the home. Anything that isn't set from who is asking gets
    /// [`irori_core::Reach::nothing`].
    pub reach: irori_core::Reach,
}

impl<'a> Turn<'a> {
    fn env(&self) -> Env<'a> {
        Env {
            core: self.core,
            config: self.config,
            history: self.history,
            db: self.db,
            log: self.log,
            owner: self.owner,
            user: self.user.clone(),
            reach: self.reach.clone(),
        }
    }
}

pub async fn read_status(turn: Turn<'_>, data_dir: &Path) -> Status {
    let env = turn.env();
    status(&env, data_dir).await
}

/// What anybody who is not an owner is told, kept for a few seconds: working it out asks the
/// model runner what it has, and every browser signed in asks every few seconds.
#[derive(Debug, Default)]
pub struct Readiness(Mutex<Option<(Instant, Status)>>);

impl Readiness {
    const FRESH: Duration = Duration::from_secs(5);

    pub async fn of(&self, turn: Turn<'_>, data_dir: &Path) -> Status {
        let kept = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|(at, _)| at.elapsed() < Self::FRESH)
            .map(|(_, status)| status.clone());
        if let Some(status) = kept {
            return status;
        }
        let status = read_status(turn, data_dir).await.for_a_person();
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((Instant::now(), status.clone()));
        status
    }

    /// The owner changed how it is set up: the next question is answered afresh.
    pub fn forget(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// `plan` is the floorplan the person is editing, when they asked from the Floorplan page with
/// it open: what the model may draw on, and nothing that is saved from here.
pub async fn take_turn(
    turn: Turn<'_>,
    scope: String,
    message: String,
    plan: Option<Floorplan>,
    attachment: Option<Attachment>,
    choice: Choice,
    tx: mpsc::Sender<ChatEvent>,
) {
    answer(turn.env(), scope, message, plan, attachment, choice, tx).await
}

/// How a turn that is no longer running came out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    Done,
    Failed(String),
    /// The person stopped it. Nothing was kept.
    Stopped,
}

/// Where an answer has got to: everything written so far, not the last piece of it, so a page
/// that arrives late reads the same answer as one that was there from the start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub text: String,
    /// The tool being run, or `queued`. `None` while the model thinks or writes.
    pub step: Option<String>,
    /// The floors and rooms the person is being asked whether to remove.
    pub asked: Vec<Removal>,
    /// The plan as the model last drew it, when it has drawn on one. Shared rather than held:
    /// every word of the answer copies this whole struct to whoever is following it.
    pub plan: Option<Arc<Floorplan>>,
    /// The helper as the model last proposed it, when it has.
    pub helper: Option<Value>,
    /// The flow as the model last suggested it, when it has. Nothing has been saved.
    pub flow: Option<Value>,
    /// The dashboard draft the model last wrote, `{id, n}`, when it has. Nothing has been saved.
    pub dashboard: Option<Value>,
    /// The dashboard as the model is writing it, when it is.
    pub building: Option<Value>,
    pub ended: Option<Ended>,
}

/// A question that was asked and is being answered, or whose answer failed.
#[derive(Debug)]
pub struct Pending {
    pub question: String,
    started: Instant,
    progress: watch::Sender<Progress>,
    stop: Notify,
}

/// What a page that wasn't there for the question needs to draw it.
#[derive(Debug, Serialize)]
pub struct PendingView {
    pub question: String,
    pub text: String,
    pub step: Option<String>,
    /// Seconds since it was asked.
    pub seconds: u64,
    /// Why it failed, once it has. Absent while it is still being answered.
    pub failed: Option<String>,
}

impl Pending {
    pub fn view(&self) -> PendingView {
        let progress = self.progress.borrow().clone();
        PendingView {
            question: self.question.clone(),
            text: progress.text,
            step: progress.step,
            seconds: self.started.elapsed().as_secs(),
            failed: match progress.ended {
                Some(Ended::Failed(why)) => Some(why),
                _ => None,
            },
        }
    }

    fn running(&self) -> bool {
        self.progress.borrow().ended.is_none()
    }

    /// The answer as events, from its first word, for a page that is here now. It ends when
    /// the answer does. The page leaving ends only this, never the answer.
    pub fn follow(&self) -> mpsc::Receiver<ChatEvent> {
        let mut progress = self.progress.subscribe();
        let (tx, rx) = mpsc::channel(32);
        tokio::spawn(async move {
            let mut sent = 0usize;
            let mut step = None;
            let mut drawn = None;
            let mut proposed = None;
            let mut suggested = None;
            let mut drafted = None;
            let mut built = None;
            let mut asked = 0usize;
            loop {
                let now = progress.borrow_and_update().clone();
                // Only ever added to, like the text: what was sent is a prefix of it.
                if let Some(more) = now.asked.get(asked..).filter(|more| !more.is_empty()) {
                    asked = now.asked.len();
                    if tx.send(ChatEvent::Confirm(more.to_vec())).await.is_err() {
                        return;
                    }
                }
                // The whole plan each time, so a page that reads it twice ends up where a page
                // that read it once did.
                if now.plan != drawn {
                    drawn = now.plan.clone();
                    if let Some(plan) = now.plan
                        && tx
                            .send(ChatEvent::Plan(Box::new((*plan).clone())))
                            .await
                            .is_err()
                    {
                        return;
                    }
                }
                if now.helper != proposed {
                    proposed = now.helper.clone();
                    if let Some(helper) = now.helper
                        && tx.send(ChatEvent::Helper(helper)).await.is_err()
                    {
                        return;
                    }
                }
                if now.flow != suggested {
                    suggested = now.flow.clone();
                    if let Some(flow) = now.flow
                        && tx.send(ChatEvent::Flow(flow)).await.is_err()
                    {
                        return;
                    }
                }
                if now.building != built {
                    built = now.building.clone();
                    if let Some(building) = now.building
                        && tx.send(ChatEvent::Building(building)).await.is_err()
                    {
                        return;
                    }
                }
                if now.dashboard != drafted {
                    drafted = now.dashboard.clone();
                    if let Some(draft) = now.dashboard
                        && tx.send(ChatEvent::Dashboard(draft)).await.is_err()
                    {
                        return;
                    }
                }
                // Text is only ever added to, so what was sent is a whole prefix of it.
                if let Some(more) = now.text.get(sent..).filter(|more| !more.is_empty()) {
                    sent = now.text.len();
                    if tx.send(ChatEvent::Delta(more.to_owned())).await.is_err() {
                        return;
                    }
                }
                if now.step != step {
                    step = now.step.clone();
                    if let Some(tool) = now.step
                        && tx.send(ChatEvent::Step(tool)).await.is_err()
                    {
                        return;
                    }
                }
                match now.ended {
                    Some(Ended::Failed(why)) => {
                        let _ = tx.send(ChatEvent::Error(why)).await;
                        return;
                    }
                    Some(Ended::Done | Ended::Stopped) => {
                        let _ = tx.send(ChatEvent::Done).await;
                        return;
                    }
                    None => {}
                }
                if progress.changed().await.is_err() {
                    let _ = tx.send(ChatEvent::Done).await;
                    return;
                }
            }
        });
        rx
    }
}

/// The questions being answered, one per conversation. Irori answers a question once it has
/// been asked, whether or not the page that asked is still open: these are what a page reads
/// when it comes back. In memory only, so a restart loses an answer that was half written.
#[derive(Debug, Default)]
pub struct Turns(Mutex<HashMap<String, Arc<Pending>>>);

impl Turns {
    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Pending>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a question for `scope`. Refused while that conversation's last question is still
    /// being answered; a failed one makes way.
    pub fn begin(&self, scope: &str, question: &str) -> Result<Arc<Pending>, String> {
        check_scope(scope_of(scope))?;
        let mut held = self.held();
        if held.get(scope).is_some_and(|pending| pending.running()) {
            return Err("The last question here is still being answered.".to_owned());
        }
        let pending = Arc::new(Pending {
            question: question.trim().to_owned(),
            started: Instant::now(),
            progress: watch::Sender::new(Progress::default()),
            stop: Notify::new(),
        });
        held.insert(scope.to_owned(), pending.clone());
        Ok(pending)
    }

    /// The question `scope` is on, or the one that failed there.
    pub fn pending(&self, scope: &str) -> Option<Arc<Pending>> {
        self.held().get(scope).cloned()
    }

    /// Stops the answer under way in `scope` and forgets a failed one. Nothing of it is kept.
    pub fn stop(&self, scope: &str) {
        if let Some(pending) = self.held().remove(scope) {
            pending.stop.notify_one();
            pending.progress.send_modify(|progress| {
                progress.ended.get_or_insert(Ended::Stopped);
            });
        }
    }

    /// Records how `pending` came out. A failure stays, so the page can say so and offer the
    /// question again; anything else is done with.
    fn settle(&self, scope: &str, pending: &Arc<Pending>, ended: Ended) {
        let keep = matches!(ended, Ended::Failed(_));
        pending.progress.send_modify(|progress| {
            progress.step = None;
            progress.ended.get_or_insert(ended);
        });
        let mut held = self.held();
        if !keep && held.get(scope).is_some_and(|now| Arc::ptr_eq(now, pending)) {
            held.remove(scope);
        }
    }

    /// Runs `work` to its end for `pending`, keeping what it says where any page can read it.
    /// `work` is handed the sender a turn writes to ([`take_turn`]).
    pub async fn run<F>(
        &self,
        scope: &str,
        pending: Arc<Pending>,
        work: impl FnOnce(mpsc::Sender<ChatEvent>) -> F,
    ) where
        F: Future<Output = ()>,
    {
        let (tx, mut rx) = mpsc::channel(32);
        let work = work(tx);
        let heard = async {
            while let Some(event) = rx.recv().await {
                match event {
                    ChatEvent::Delta(delta) => pending.progress.send_modify(|progress| {
                        progress.text.push_str(&delta);
                        progress.step = None;
                    }),
                    ChatEvent::Step(tool) => {
                        pending
                            .progress
                            .send_modify(|progress| progress.step = Some(tool));
                    }
                    ChatEvent::Confirm(removals) => {
                        pending
                            .progress
                            .send_modify(|progress| progress.asked.extend(removals));
                    }
                    ChatEvent::Plan(plan) => {
                        pending
                            .progress
                            .send_modify(|progress| progress.plan = Some(Arc::new(*plan)));
                    }
                    ChatEvent::Helper(helper) => {
                        pending
                            .progress
                            .send_modify(|progress| progress.helper = Some(helper));
                    }
                    ChatEvent::Flow(flow) => {
                        pending
                            .progress
                            .send_modify(|progress| progress.flow = Some(flow));
                    }
                    ChatEvent::Dashboard(draft) => {
                        pending.progress.send_modify(|progress| {
                            progress.dashboard = Some(draft);
                            progress.building = None;
                        });
                    }
                    ChatEvent::Building(building) => {
                        pending
                            .progress
                            .send_modify(|progress| progress.building = Some(building));
                    }
                    ChatEvent::Error(why) => return Ended::Failed(why),
                    ChatEvent::Done => return Ended::Done,
                }
            }
            Ended::Failed("The model did not answer.".to_owned())
        };
        let ended = tokio::select! {
            () = pending.stop.notified() => Ended::Stopped,
            (ended, ()) = async { tokio::join!(heard, work) } => ended,
        };
        self.settle(scope, &pending, ended);
    }
}

/// What Irori's own Ollama has said lately. Empty when the Ollama here isn't Irori's.
pub fn model_log(data_dir: &Path) -> Vec<String> {
    ollama::log(data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in `claude` that answers a question with a tool call the first time and with
    /// words once it has been given a result. Nothing here touches a real login.
    #[cfg(unix)]
    #[allow(clippy::unwrap_used)]
    fn stand_in(dir: &Path) -> claude::Settings {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("claude");
        std::fs::write(
            &path,
            "#!/bin/sh\n\
             cat > \"$0.prompt\"\n\
             if grep -q '^read_flow: ' \"$0.prompt\"; then\n\
               printf '%s\n' '{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"It is on.\"}}}'\n\
             else\n\
               printf '%s\n' '{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Looking.\\n<tool_\"}}}'\n\
               printf '%s\n' '{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"call>{\\\"name\\\":\\\"read_flow\\\",\\\"arguments\\\":{\\\"id\\\":\\\"kettle\\\"}}</tool_call>\"}}}'\n\
             fi\n\
             printf '%s\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"\",\"usage\":{\"input_tokens\":9000,\"output_tokens\":4}}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        claude::Settings {
            path,
            model: String::new(),
            effort: String::new(),
            work_dir: dir.join("work"),
        }
    }

    #[test]
    fn a_person_is_told_when_the_default_is_not_ready() {
        let one = |id, ready, cloud| Connection {
            id,
            ready,
            model: "qwen3:4b".to_owned(),
            detail: "There is 1.2 GB of free memory.".to_owned(),
            cloud,
            efforts: Vec::new(),
        };
        let status = Status {
            ready: true,
            mode: Mode::Local,
            model: Some("qwen3:4b".to_owned()),
            detail: String::new(),
            credential: "",
            local_tag: String::new(),
            library: String::new(),
            library_index: "",
            ollama: "",
            managed: false,
            pulled: Vec::new(),
            preset: CloudPreset::Grok,
            base_url: String::new(),
            cloud_model: String::new(),
            cloud: false,
            connections: vec![one(Mode::Local, false, false), one(Mode::Cloud, true, true)],
            memory_free: 0,
            memory_total: 0,
            local_context: 0,
            context_min: 0,
            context_max: 0,
            context: 0,
            instructions: String::new(),
            instructions_max: 0,
            subscription: SubscriptionStatus::default(),
        }
        .for_a_person();
        assert!(status.detail.contains("not ready"), "{}", status.detail);
        assert!(
            !status.detail.contains("on this machine"),
            "{}",
            status.detail
        );
        // Nothing of the owner's setup is in it.
        assert!(
            status
                .connections
                .iter()
                .all(|one| one.model.is_empty() && one.detail.is_empty())
        );
    }

    #[test]
    fn a_chosen_effort_is_not_overridden_for_a_dashboard() {
        let conversation = Conversation::from_turns("You are the assistant.", &[], "A hall page.");
        let board = Some(("dashboard:hall", false, true));
        let grok = "https://api.x.ai/v1/chat/completions";
        // Without a choice, a dashboard asks Grok to think less.
        let body = openai_body(grok, "grok-4.7", None, &conversation, board, true);
        assert_eq!(body["reasoning_effort"], "low");
        // With one, the choice stands.
        let body = openai_body(grok, "grok-4.7", Some("high"), &conversation, board, true);
        assert_eq!(body["reasoning_effort"], "high");
        // A dashboard keeps its larger room, with or without an effort.
        let model = "claude-opus-5-5";
        let body = anthropic_body(model, None, &conversation, board);
        assert_eq!(body["max_tokens"], 32_000);
        let body = anthropic_body(model, Some("high"), &conversation, board);
        assert_eq!(body["max_tokens"], 32_000);
        assert_eq!(body["output_config"]["effort"], "high");
        // Elsewhere an effort raises the room to 16,000.
        let body = anthropic_body(model, None, &conversation, None);
        assert_eq!(body["max_tokens"], 1024);
        let body = anthropic_body(model, Some("low"), &conversation, None);
        assert_eq!(body["max_tokens"], 16_000);
    }

    #[cfg(unix)]
    #[allow(clippy::unwrap_used)]
    #[tokio::test]
    async fn claude_code_cut_off_in_a_file_drafts_nothing_whole() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let mut settings = stand_in(dir.path());
        // Starts the page and stops at its length limit inside it.
        let line = |value: Value| format!("printf '%s\\n' '{value}'\n");
        let script = format!(
            "#!/bin/sh\ncat > /dev/null\n{}{}{}",
            line(
                json!({"type": "stream_event", "event": {"type": "content_block_delta",
                "delta": {"type": "text_delta", "text": "```file:index.html\n<button data-"}}})
            ),
            line(
                json!({"type": "stream_event", "event": {"type": "message_delta",
                "delta": {"stop_reason": "max_tokens"}}})
            ),
            line(
                json!({"type": "result", "subtype": "success", "is_error": false,
                "result": "", "stop_reason": "max_tokens"})
            ),
        );
        settings.path = dir.path().join("stops");
        std::fs::write(&settings.path, script).unwrap();
        std::fs::set_permissions(&settings.path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let conversation = Conversation::from_turns("You are the assistant.", &[], "A hall page.");
        let (tx, _rx) = mpsc::channel(64);
        let tools = Some(("dashboard:hall", false, true));
        let (outcome, _) = complete_claude(&settings, &conversation, tools, &tx)
            .await
            .unwrap();
        let Outcome::Tools { calls, .. } = outcome else {
            panic!("the files make a call");
        };
        assert_eq!(calls.len(), 1);
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        // Marked, so that the call is refused and nothing is drafted from half a page.
        assert_eq!(args[CUT_OFF], true, "{args}");
        assert_eq!(args[IRORI_MADE], true, "{args}");
    }

    #[cfg(unix)]
    #[allow(clippy::unwrap_used)]
    #[tokio::test]
    async fn claude_code_writes_a_dashboard_in_its_words() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let mut settings = stand_in(dir.path());
        // Writes the page as a file block, split over two pieces, and makes no call.
        let delta = |text: &str| {
            let line = json!({"type": "stream_event", "event": {"type": "content_block_delta",
                "delta": {"type": "text_delta", "text": text}}});
            format!("printf '%s\\n' '{line}'\n")
        };
        let script = format!(
            "#!/bin/sh\ncat > /dev/null\n{}{}{}\
             printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"\"}}'\n",
            delta("Making it.\n```file:index.html\n<button "),
            delta("data-irori-ask>Change</button>\n"),
            delta("```\nDone.\n"),
        );
        settings.path = dir.path().join("writes");
        std::fs::write(&settings.path, script).unwrap();
        std::fs::set_permissions(&settings.path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let conversation = Conversation::from_turns("You are the assistant.", &[], "A hall page.");
        let (tx, mut rx) = mpsc::channel(64);
        let tools = Some(("dashboard:hall", false, true));
        let (outcome, _) = complete_claude(&settings, &conversation, tools, &tx)
            .await
            .unwrap();
        let Outcome::Tools { said, calls } = outcome else {
            panic!("the files make a draft");
        };
        // The page goes to the draft, not into the chat.
        assert_eq!(said, "Making it.\nDone.\n");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "propose_dashboard");
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(args["id"], "hall");
        assert_eq!(
            args["files"]["index.html"],
            "<button data-irori-ask>Change</button>\n"
        );
        let mut building = false;
        while let Ok(event) = rx.try_recv() {
            building |= matches!(event, ChatEvent::Building(_));
        }
        assert!(building, "the page saw the dashboard take shape");
    }

    #[cfg(unix)]
    #[allow(clippy::unwrap_used)]
    #[tokio::test]
    async fn claude_code_is_asked_for_tools_and_given_their_results() {
        let dir = tempfile::tempdir().unwrap();
        let settings = stand_in(dir.path());
        let mut conversation =
            Conversation::from_turns("You are the assistant.", &[], "Is the kettle flow on?");
        let (tx, mut rx) = mpsc::channel(64);
        let tools = Some(("automation:kettle", false, true));
        let (outcome, used) = complete_claude(&settings, &conversation, tools, &tx)
            .await
            .unwrap();
        let Outcome::Tools { said, calls } = outcome else {
            let script = std::fs::read_to_string(dir.path().join("claude")).unwrap();
            panic!("it asked for a tool: {script}");
        };
        // The words before the call are shown, and the call itself never is.
        assert_eq!(said, "Looking.\n");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_flow");
        assert!(used >= 9000);
        let mut shown = String::new();
        while let Ok(ChatEvent::Delta(words)) = rx.try_recv() {
            shown.push_str(&words);
        }
        assert_eq!(shown, "Looking.\n");
        // What Claude Code was handed has Irori's tools in it, and none of its own.
        let prompt = std::fs::read_to_string(dir.path().join("claude.prompt")).unwrap();
        assert!(prompt.contains("You are the assistant.") && prompt.contains("- read_flow:"));

        conversation.tool(&calls[0], "{\"enabled\":true}");
        let (outcome, _) = complete_claude(&settings, &conversation, tools, &tx)
            .await
            .unwrap();
        assert!(matches!(outcome, Outcome::Text(text) if text == "It is on."));
        let prompt = std::fs::read_to_string(dir.path().join("claude.prompt")).unwrap();
        assert!(prompt.contains("<tool_result>\nread_flow: {\"enabled\":true}"));
    }

    #[test]
    fn a_sign_in_problem_says_what_to_run() {
        assert!(claude_said("Invalid API key · Please run /login").contains("claude auth login"));
        assert!(claude_said("You've reached your usage limit").contains("usage limit"));
        assert_eq!(claude_said("boom"), "boom");
    }

    #[test]
    fn a_dashboard_draft_needs_a_name_an_icon_and_the_ask_button() {
        let page = |html: &str| crate::server::dashboards::Saved {
            dashboard: irori_types::dashboard::Dashboard {
                name: "Hall".to_owned(),
                description: String::new(),
                icon: "M4 4h16v16H4z".to_owned(),
                bridge: irori_types::dashboard::BRIDGE,
                theme: irori_types::dashboard::Theme::Dark,
                entities: vec!["light.*".to_owned()],
                control: Vec::new(),
                people: Vec::new(),
            },
            files: std::collections::BTreeMap::from([("index.html".to_owned(), html.to_owned())]),
        };
        let good = page("<button data-irori-ask>Change</button>");
        assert_eq!(unfit(&good, true), None);
        assert_eq!(unfit(&page("<script>irori.ask()</script>"), true), None);

        let mut unnamed = good.clone();
        unnamed.dashboard.name = "dashboard".to_owned();
        assert!(unfit(&unnamed, true).is_some_and(|why| why.contains("name")));
        // A later change may keep a name the person chose, whatever it is.
        assert_eq!(unfit(&unnamed, false), None);

        let mut no_icon = good.clone();
        no_icon.dashboard.icon = " ".to_owned();
        assert!(unfit(&no_icon, false).is_some_and(|why| why.contains("icon")));

        assert!(
            unfit(&page("<button>Change</button>"), false)
                .is_some_and(|why| why.contains("data-irori-ask"))
        );
    }

    #[test]
    fn a_dashboard_is_shown_to_the_model_as_it_writes_one() {
        let saved = crate::server::dashboards::Saved {
            dashboard: irori_types::dashboard::Dashboard {
                name: "Hall".to_owned(),
                description: String::new(),
                icon: String::new(),
                bridge: irori_types::dashboard::BRIDGE,
                theme: irori_types::dashboard::Theme::Dark,
                entities: Vec::new(),
                control: Vec::new(),
                people: Vec::new(),
            },
            files: std::collections::BTreeMap::from([
                ("app.js".to_owned(), "go()\n".to_owned()),
                ("index.html".to_owned(), "<p>hi</p>".to_owned()),
            ]),
        };
        let id = irori_types::DashboardId::try_from("hall".to_owned()).expect("an id");
        let text = dashboard_now(&id, "saved", &saved);
        let mut blocks = irori_assist::FileBlocks::default();
        let mut files = Vec::new();
        for block in blocks.push(&text).into_iter().chain(blocks.finish()) {
            if let irori_assist::Block::File { path, text } = block {
                files.push((path, text));
            }
        }
        assert_eq!(
            files,
            [
                ("app.js".to_owned(), "go()\n".to_owned()),
                ("index.html".to_owned(), "<p>hi</p>\n".to_owned()),
            ]
        );
    }

    #[test]
    fn a_providers_list_of_models_is_read_for_its_ids() {
        let openai = br#"{"object":"list","data":[
            {"id":"gpt-4o-mini","object":"model","owned_by":"system"},
            {"id":"gpt-4o","object":"model"},
            {"id":"gpt-4o","object":"model"},
            {"id":"  "},
            {"object":"model"}
        ]}"#;
        assert_eq!(model_names(openai, true), ["gpt-4o", "gpt-4o-mini"]);
        // Anthropic's is newest first, and stays so.
        let anthropic = br#"{"data":[
            {"type":"model","id":"claude-opus-5-5","display_name":"Claude Opus 5.5"},
            {"type":"model","id":"claude-haiku-5-5"}
        ],"has_more":false}"#;
        assert_eq!(
            model_names(anthropic, false),
            ["claude-opus-5-5", "claude-haiku-5-5"]
        );
        // Anything that isn't a list of models is no suggestions, not an error.
        for nothing in [&b"not json"[..], b"{}", b"[]", br#"{"data":{}}"#, b""] {
            assert!(model_names(nothing, true).is_empty());
        }
    }

    #[test]
    fn a_model_that_went_quiet_is_explained() {
        assert!(explained(WENT_QUIET).contains("too long"));
    }

    #[test]
    fn a_model_name_is_one_part_of_the_address() {
        assert_eq!(
            model_address("https://api.anthropic.com", "claude-opus-5-5").as_deref(),
            Some("https://api.anthropic.com/v1/models/claude-opus-5-5")
        );
        assert_eq!(
            model_address("https://api.anthropic.com", "../x?y#z").as_deref(),
            Some("https://api.anthropic.com/v1/models/..%2Fx%3Fy%23z")
        );
        assert_eq!(model_address("not a url", "m"), None);
    }

    #[test]
    fn a_killed_model_is_explained_as_memory() {
        let said = explained(
            "the model refused (500 Internal Server Error): {\"error\":\"llama-server process has terminated: signal: killed\"}",
        );
        assert!(said.contains("memory"), "{said}");
        assert_eq!(explained("no such model"), "no such model");
    }

    fn exchange(ask: &str, reply: &str) -> [Remembered; 2] {
        [
            Remembered {
                role: Role::User,
                body: ask.to_owned(),
            },
            Remembered {
                role: Role::Assistant,
                body: reply.to_owned(),
            },
        ]
    }

    fn stamps(db: &Path, scope: &str) -> anyhow::Result<Vec<String>> {
        let conn = open_db(db).map_err(anyhow::Error::msg)?;
        let mut statement =
            conn.prepare("SELECT created_at FROM assistant_message WHERE scope = ?1 ORDER BY seq")?;
        let rows = statement.query_map([scope], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn store(db: &Path, ask: &str, reply: &str) -> anyhow::Result<()> {
        store_turns(db, "general", exchange(ask, reply), None).map_err(anyhow::Error::msg)
    }

    fn kept(db: &Path) -> anyhow::Result<Vec<Remembered>> {
        load_turns(db, "general").map_err(anyhow::Error::msg)
    }

    #[test]
    fn an_exchange_is_added_to_what_is_there_and_not_written_over_it() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("irori.db");
        // Both of these read the scope while it was empty, as two overlapping asks would.
        store(&db, "one", "first")?;
        store(&db, "two", "second")?;
        let bodies: Vec<String> = kept(&db)?.into_iter().map(|turn| turn.body).collect();
        assert_eq!(bodies, ["one", "first", "two", "second"]);
        Ok(())
    }

    #[test]
    fn one_long_chat_is_cut_before_it_pushes_out_somebody_elses() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("irori.db");
        store_turns(&db, "general#leo", exchange("hello", "hi"), None)
            .map_err(anyhow::Error::msg)?;
        // Past the cap for everything kept, by chats that were all said after Leo's.
        let big = "x".repeat(irori_assist::LIMIT_BYTES / 2 - 8);
        for who in 0..40 {
            store_turns(&db, &format!("general#p{who}"), exchange(&big, &big), None)
                .map_err(anyhow::Error::msg)?;
        }
        let left: Vec<String> = load_turns(&db, "general#leo")
            .map_err(anyhow::Error::msg)?
            .into_iter()
            .map(|turn| turn.body)
            .collect();
        assert_eq!(
            left,
            ["hello", "hi"],
            "the short chat is not the oldest to go"
        );
        Ok(())
    }

    #[test]
    fn older_turns_keep_the_time_they_were_said() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("irori.db");
        store(&db, "one", "first")?;
        let before = stamps(&db, "general")?;
        std::thread::sleep(Duration::from_millis(5));
        store(&db, "two", "second")?;
        let after = stamps(&db, "general")?;
        assert_eq!(after[..2], before[..]);
        assert!(after[2] > before[1]);
        Ok(())
    }

    #[test]
    fn a_full_view_drops_its_oldest_turns() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("irori.db");
        for n in 0..irori_assist::LIMIT_MESSAGES {
            store(&db, &format!("ask {n}"), "reply")?;
        }
        let turns = kept(&db)?;
        assert_eq!(turns.len(), irori_assist::LIMIT_MESSAGES);
        assert_eq!(
            turns[0].body,
            format!("ask {}", irori_assist::LIMIT_MESSAGES / 2)
        );
        store(&db, "big", &"x".repeat(irori_assist::LIMIT_BYTES + 10))?;
        let turns = kept(&db)?;
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].body.len(), irori_assist::LIMIT_BYTES);
        Ok(())
    }

    #[test]
    fn settings_is_a_conversation_and_nonsense_is_not() {
        assert!(check_scope("settings").is_ok());
        assert!(check_scope("general").is_ok());
        assert!(check_scope("device:lamp").is_ok());
        assert!(check_scope("floorplan:ground").is_ok());
        assert!(check_scope("floorplan:").is_err());
        assert!(check_scope("new-dashboard").is_ok());
        assert!(check_scope("dashboard:hall_tablet").is_ok());
        assert!(check_scope("dashboard:").is_err());
        assert_eq!(
            floor_of("floorplan:ground").map(|floor| floor.to_string()),
            Some("ground".to_owned())
        );
        assert_eq!(floor_of("device:ground"), None);
        assert!(check_scope("settings:lamp").is_err());
        assert!(check_scope("logs").is_err());
    }

    fn shown(media_type: &str) -> Conversation {
        let mut conversation = Conversation::from_turns("system", &[], "Draw this.");
        conversation.items.clear();
        conversation.items.push(Item::Shown(
            "Draw this.".into(),
            Attachment {
                name: "plan".into(),
                media_type: media_type.into(),
                data: "QUJD".into(),
            },
        ));
        conversation
    }

    /// Each provider is handed a file in its own words, with the question beside it.
    #[test]
    fn a_file_goes_to_each_provider_the_way_it_reads_one() {
        let png = shown("image/png");
        let openai = &openai_messages(&png)[1]["content"];
        assert_eq!(openai[0]["text"], "Draw this.");
        assert_eq!(openai[1]["image_url"]["url"], "data:image/png;base64,QUJD");
        let anthropic = &anthropic_messages(&png)[0]["content"];
        assert_eq!(anthropic[0]["type"], "image");
        assert_eq!(anthropic[0]["source"]["data"], "QUJD");
        assert_eq!(anthropic[1]["text"], "Draw this.");
        assert_eq!(ollama_messages(&png)[1]["images"][0], "QUJD");

        let pdf = shown("application/pdf");
        assert_eq!(
            anthropic_messages(&pdf)[0]["content"][0]["type"],
            "document"
        );
        let file = &openai_messages(&pdf)[1]["content"][1];
        assert_eq!(file["type"], "file");
        assert_eq!(
            file["file"]["file_data"],
            "data:application/pdf;base64,QUJD"
        );
    }

    #[test]
    fn a_file_has_to_be_a_picture_or_a_pdf_and_whole() {
        let file = |media_type: &str, data: &str| Attachment {
            name: "plan.png".into(),
            media_type: media_type.into(),
            data: data.into(),
        };
        assert!(file("image/png", "QUJD").check().is_ok());
        assert!(file("application/pdf", "QUJD").check().is_ok());
        assert!(file("text/html", "QUJD").check().is_err());
        assert!(file("image/png", "").check().is_err());
        assert!(file("image/png", "not base64!").check().is_err());
        let huge = "A".repeat(Attachment::MOST + 1);
        assert!(file("image/png", &huge).check().is_err());
        let named = Attachment {
            name: "a\nb".repeat(60),
            ..file("image/png", "QUJD")
        };
        assert!(named.said().chars().count() <= 80 && !named.said().contains('\n'));
    }

    #[test]
    fn what_a_tool_found_says_when_it_was_cut_short() {
        assert_eq!(fitted("short", 100), "short");
        let long = fitted(&"wall\n".repeat(100), 120);
        assert_eq!(long.chars().count(), 120);
        assert!(long.ends_with("cut short here.)"), "{long}");
    }

    #[test]
    fn every_dashboard_call_of_a_cut_off_answer_is_marked() {
        let call = |name: &str, arguments: &str| ToolCall {
            id: "c".to_owned(),
            name: name.to_owned(),
            arguments: arguments.to_owned(),
        };
        let mut calls = vec![
            call(
                "propose_dashboard",
                r#"{"id":"hall","files":{"index.html":"<p"}}"#,
            ),
            // Cut off in the middle of its own arguments.
            call("propose_dashboard", r#"{"id":"hall","files":{"index.ht"#),
            call("read_entities", "{}"),
        ];
        mark_cut_off(&mut calls);
        let args =
            |n: usize| serde_json::from_str::<Value>(&calls[n].arguments).unwrap_or_default();
        assert_eq!(args(0)[CUT_OFF], true);
        assert_eq!(args(0)["id"], "hall");
        assert_eq!(args(1)[CUT_OFF], true);
        assert_eq!(calls[2].arguments, "{}");
    }

    #[test]
    fn a_dashboard_is_read_as_json_its_text_or_toml() {
        let object = json!({ "name": "Hall", "bridge": 1 });
        assert_eq!(dashboard_sent(Some(&object)), Ok(object.clone()));
        assert_eq!(
            dashboard_sent(Some(&json!("{\"name\":\"Hall\",\"bridge\":1}"))),
            Ok(object.clone())
        );
        assert_eq!(
            dashboard_sent(Some(&json!("name = \"Hall\"\nbridge = 1\n"))),
            Ok(object)
        );
        assert_eq!(dashboard_sent(None), Ok(Value::Null));
        assert_eq!(dashboard_sent(Some(&json!(""))), Ok(Value::Null));
        let broken = dashboard_sent(Some(&json!("{\"name\": \"Hall\"")));
        assert!(
            broken
                .as_ref()
                .is_err_and(|why| why.contains("neither JSON nor TOML")),
            "{broken:?}"
        );
        assert!(dashboard_sent(Some(&json!("[1, 2]"))).is_err());
    }

    #[test]
    fn a_dashboard_too_large_for_the_prompt_is_read_whole() {
        let mut conversation = Conversation::from_turns("system", &[], "Change it");
        let call = |name: &str| ToolCall {
            id: "1".into(),
            name: name.into(),
            arguments: "{}".into(),
        };
        let large = "x".repeat(DASHBOARD_SHOWN + 1);
        conversation.tool(&call("read_dashboard"), &large);
        conversation.tool(&call("list_entities"), &large);
        let bodies: Vec<&String> = conversation
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Result { body, .. } => Some(body),
                _ => None,
            })
            .collect();
        assert_eq!(bodies[0], &large);
        assert_eq!(bodies[1].chars().count(), TOOL_ANSWER);
    }

    #[test]
    fn a_log_is_read_newest_first_filtered_and_to_a_size() {
        let lines: Vec<String> = (0..50)
            .map(|n| format!("line {n} {}", if n % 2 == 0 { "WARN odd" } else { "fine" }))
            .collect();
        let all = newest(&lines, None, 100);
        assert!(all.ends_with("line 49 fine"), "{all}");
        assert!(all.starts_with('('), "{all}");
        assert!(!all.contains("line 1 "), "{all}");
        let warned = newest(&lines, Some("warn"), 10_000);
        assert!(warned.starts_with("line 0 WARN odd"), "{warned}");
        assert!(!warned.contains("fine"), "{warned}");
        assert_eq!(
            newest(&lines, Some("nope"), 100),
            "No line in that log contains `nope`."
        );
        assert_eq!(newest(&[], None, 100), "That log is empty.");
    }

    #[test]
    fn a_line_is_trouble_by_the_word_in_it() {
        assert_eq!(trouble("2026 ERROR it broke"), Some(true));
        assert_eq!(trouble("2026  WARN careful"), Some(false));
        assert_eq!(trouble("a warning: careful"), Some(false));
        assert_eq!(trouble("2 ERRORS were dropped"), None);
        assert_eq!(trouble("INFO fine"), None);
    }

    /// A model that says a word and then never finishes.
    async fn stalls(tx: mpsc::Sender<ChatEvent>) {
        let _ = tx.send(ChatEvent::Step("list_devices".into())).await;
        let _ = tx.send(ChatEvent::Delta("So far".into())).await;
        std::future::pending::<()>().await;
    }

    #[tokio::test]
    async fn a_question_being_answered_can_be_read_by_a_page_that_arrives_late() {
        let turns = Arc::new(Turns::default());
        let pending = turns.begin("general", " What is on? ").expect("taken");
        let running = turns.clone();
        let task = tokio::spawn(async move { running.run("general", pending, stalls).await });
        // A second question in the same conversation waits its turn; another one doesn't.
        let mut late = loop {
            let pending = turns.pending("general").expect("still there");
            if pending.view().text == "So far" {
                break pending.follow();
            }
            tokio::task::yield_now().await;
        };
        assert!(turns.begin("general", "And this?").is_err());
        assert!(turns.begin("device:lamp", "And this?").is_ok());
        let view = turns.pending("general").expect("still there").view();
        assert_eq!(view.question, "What is on?");
        assert_eq!(view.failed, None);
        assert!(matches!(late.recv().await, Some(ChatEvent::Delta(text)) if text == "So far"));

        // Stopping it ends it for everyone, and keeps nothing.
        turns.stop("general");
        task.await.expect("the turn ended");
        assert!(matches!(late.recv().await, Some(ChatEvent::Done)));
        assert!(turns.pending("general").is_none());
        assert!(turns.begin("general", "And this?").is_ok());
    }

    #[tokio::test]
    async fn a_failed_answer_is_remembered_until_the_next_question() {
        let turns = Turns::default();
        let pending = turns.begin("general", "What is on?").expect("taken");
        turns
            .run("general", pending, |tx| async move {
                let _ = tx.send(ChatEvent::Delta("Half".into())).await;
                let _ = tx
                    .send(ChatEvent::Error("the model fell over".into()))
                    .await;
            })
            .await;
        let view = turns.pending("general").expect("kept").view();
        assert_eq!(view.question, "What is on?");
        assert_eq!(view.failed.as_deref(), Some("the model fell over"));
        let mut late = turns.pending("general").expect("kept").follow();
        assert!(matches!(late.recv().await, Some(ChatEvent::Delta(_))));
        assert!(matches!(late.recv().await, Some(ChatEvent::Error(_))));

        // Asking again takes its place, and an answer that ends well leaves nothing behind.
        let pending = turns.begin("general", "What is on?").expect("taken again");
        turns
            .run("general", pending, |tx| async move {
                let _ = tx.send(ChatEvent::Done).await;
            })
            .await;
        assert!(turns.pending("general").is_none());
    }

    #[test]
    fn a_suggestion_is_shown_only_when_it_would_be_saved() {
        let refused = serde_json::json!({
            "ok": false,
            "problems": [{ "severity": "error", "node": "on", "message": "no such entity" }]
        });
        let why = suggested_flow(&refused).expect_err("refused");
        assert!(why.contains("`on`"), "{why}");
        assert!(why.contains("no such entity"), "{why}");

        let warned = serde_json::json!({
            "ok": true,
            "flow": { "id": "hall" },
            "problems": [{ "severity": "warning", "message": "this never runs" }]
        });
        let (flow, warnings) = suggested_flow(&warned).expect("shown");
        assert_eq!(flow["id"], "hall");
        assert_eq!(warnings, ["this never runs"]);

        let empty = serde_json::json!({ "ok": true, "problems": [] });
        assert!(suggested_flow(&empty).is_err());
    }

    /// Suggests a flow, then never finishes, so a page can arrive in the middle.
    async fn suggests(tx: mpsc::Sender<ChatEvent>) {
        let _ = tx
            .send(ChatEvent::Flow(serde_json::json!({ "id": "hall" })))
            .await;
        let _ = tx.send(ChatEvent::Delta("Dimmer.".into())).await;
        std::future::pending::<()>().await;
    }

    #[tokio::test]
    async fn a_suggestion_can_be_read_by_a_page_that_arrives_late() {
        let turns = Arc::new(Turns::default());
        let pending = turns.begin("automation:hall", "Dimmer").expect("taken");
        let running = Arc::clone(&turns);
        let task =
            tokio::spawn(async move { running.run("automation:hall", pending, suggests).await });
        let mut late = loop {
            let pending = turns.pending("automation:hall").expect("still there");
            if pending.view().text == "Dimmer." {
                break pending.follow();
            }
            tokio::task::yield_now().await;
        };
        let mut saw_flow = false;
        let mut saw_text = false;
        while let Some(event) = late.recv().await {
            match event {
                ChatEvent::Flow(flow) => {
                    assert_eq!(flow["id"], "hall");
                    saw_flow = true;
                }
                ChatEvent::Delta(text) if text == "Dimmer." => saw_text = true,
                ChatEvent::Done => break,
                _ => {}
            }
            if saw_flow && saw_text {
                break;
            }
        }
        assert!(saw_flow, "the suggestion was not in the stream");
        assert!(saw_text);
        turns.stop("automation:hall");
        task.await.expect("the turn ended");
    }
}
