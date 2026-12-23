//! Claude Code as the assistant's model: the person's own `claude` program, run on this machine.
//!
//! Irori does not sign in to anything and never sees the person's Claude login. Claude Code keeps
//! that itself, and Irori only starts the program and reads what it prints. Nothing here reads,
//! copies or stores a token, and no request is made to Anthropic by Irori on the person's behalf.
//!
//! Claude Code is used as a plain model: every one of its own tools is switched off, and Irori's
//! tools are described in the prompt and asked for as `<tool_call>` blocks, which Irori runs
//! itself. That keeps every check Irori makes before it acts (who is asking, what they may
//! reach, what needs confirming) in force, as with any other model.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use irori_assist::ToolCall;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdout, Command};

/// The oldest Claude Code Irori drives. It is the version OpenCode's provider also asks for.
pub const MIN_VERSION: [u32; 3] = [2, 1, 248];
/// The command that signs Claude Code in, which the person runs themselves.
pub const LOGIN_COMMAND: &str = "claude auth login";
/// [`LOGIN_COMMAND`] with the program Irori found, so that a shell with another `PATH` runs the
/// same one.
pub fn login_command(found: Option<&Path>) -> String {
    match found.and_then(Path::to_str) {
        Some(path) if path.contains([' ', '\'', '"', '$', '`', '\\']) => {
            format!("'{}' auth login", path.replace('\'', r"'\''"))
        }
        Some(path) => format!("{path} auth login"),
        None => LOGIN_COMMAND.to_owned(),
    }
}
/// Model aliases Claude Code understands, offered as suggestions. Any other name is accepted.
pub const MODELS: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];
/// Anthropic's own installer for Claude Code.
const INSTALL_URL: &str = "https://claude.ai/install.sh";
/// How long a reading of the install stays good, so a page that asks often runs nothing often.
const FRESH: Duration = Duration::from_secs(10);
const OPEN: &str = "<tool_call>";
const CLOSE: &str = "</tool_call>";

/// What Irori found out about the Claude Code on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// No `claude` program was found.
    NotFound,
    /// It was found, but is older than [`MIN_VERSION`].
    TooOld,
    /// It was found and is recent enough. Whether it is signed in has not been looked at.
    Installed,
    /// It is not signed in.
    NotSignedIn,
    /// It is installed and signed in.
    Ready,
    /// It was found but did not run as expected.
    Broken(String),
}

impl Health {
    /// The word the page switches on.
    pub fn word(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::TooOld => "too_old",
            Self::Installed => "installed",
            Self::NotSignedIn => "not_signed_in",
            Self::Ready => "ready",
            Self::Broken(_) => "broken",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub health: Health,
    pub version: Option<String>,
    pub path: Option<PathBuf>,
}

/// The install, as last read, and whether the login was part of it.
static LAST: Mutex<Option<(Instant, bool, Check)>> = Mutex::new(None);

/// The last answer to "is it signed in?", and the program and version it was about. A reading
/// that doesn't ask again uses it, so a page that only looks at the install does not lose it.
static SIGNED: Mutex<Option<(PathBuf, String, Health)>> = Mutex::new(None);

fn remember(check: &mut Check, asked: bool) {
    let (Some(path), Some(version)) = (&check.path, &check.version) else {
        return;
    };
    let mut signed = SIGNED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if asked && matches!(check.health, Health::Ready | Health::NotSignedIn) {
        *signed = Some((path.clone(), version.clone(), check.health.clone()));
    } else if !asked
        && check.health == Health::Installed
        && let Some((of, at, health)) = signed.as_ref()
        && of == path
        && at == version
    {
        check.health = health.clone();
    }
}

/// Forgets the sign-in answer, after Claude Code said it is not signed in.
pub fn forget_login() {
    *SIGNED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    forget();
}

/// Forgets what was last read, so the next [`inspect`] looks again.
pub fn forget() {
    *LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

/// Where `claude` is. `IRORI_CLAUDE_PATH` wins when it is set, and is then the only place
/// looked at. Otherwise the search path, and then the folders the installer uses, since a
/// service often has a shorter path than a terminal.
pub fn locate() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("IRORI_CLAUDE_PATH").filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        return runnable(&path).then_some(path);
    }
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    if let Some(home) = std::env::var_os(home).map(PathBuf::from) {
        folders.push(home.join(".local/bin"));
        folders.push(home.join(".claude/local"));
    }
    let name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    folders
        .into_iter()
        .map(|folder| folder.join(name))
        .find(|path| runnable(path))
}

fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// A command for Claude Code with what would switch it to another login taken away: an API key
/// in Irori's own environment must not decide whose account answers.
fn command(path: &Path) -> Command {
    let mut command = Command::new(path);
    for name in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        // Set inside a Claude Code session, where it would refuse to start another.
        "CLAUDECODE",
    ] {
        command.env_remove(name);
    }
    command.stdin(Stdio::null()).kill_on_drop(true);
    command
}

/// Looks at the install: whether it is there, recent enough and, when `with_login`, signed in.
/// What is read is kept for a few seconds.
pub async fn inspect(with_login: bool) -> Check {
    {
        let last = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((at, had_login, check)) = last.as_ref()
            && at.elapsed() < FRESH
            && (*had_login || !with_login)
        {
            return check.clone();
        }
    }
    let mut check = match locate() {
        Some(path) => inspect_at(&path, with_login).await,
        None => Check {
            health: Health::NotFound,
            version: None,
            path: None,
        },
    };
    remember(&mut check, with_login);
    *LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some((Instant::now(), with_login, check.clone()));
    check
}

async fn inspect_at(path: &Path, with_login: bool) -> Check {
    let mut check = Check {
        health: Health::Installed,
        version: None,
        path: Some(path.to_owned()),
    };
    let output = match run(path, &["--version"], Duration::from_secs(10)).await {
        Ok(output) if output.success => output.stdout,
        Ok(_) | Err(_) => {
            check.health = Health::Broken("The command `claude --version` failed.".to_owned());
            return check;
        }
    };
    let Some(version) = output.split_whitespace().next().map(str::to_owned) else {
        check.health = Health::Broken("The command `claude --version` gave no output.".to_owned());
        return check;
    };
    let Some(numbers) = parse_version(&version) else {
        check.health = Health::Broken(format!(
            "The command `claude --version` gave this output: “{}”.",
            output.trim()
        ));
        return check;
    };
    check.version = Some(version);
    if numbers < MIN_VERSION {
        check.health = Health::TooOld;
        return check;
    }
    if with_login {
        check.health = match run(path, &["auth", "status", "--json"], Duration::from_secs(20)).await
        {
            Ok(output) if signed_in(output.success, &output.stdout) => Health::Ready,
            Ok(_) => Health::NotSignedIn,
            Err(error) => Health::Broken(error),
        };
    }
    check
}

fn parse_version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.split('.');
    let mut number = || {
        let part = parts.next()?;
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    Some([number()?, number()?, number()?])
}

/// Whether `claude auth status` says there is a login. The JSON says it when it can; otherwise
/// the program's own exit status does. Nothing else in what it prints is read, kept or shown.
fn signed_in(success: bool, stdout: &str) -> bool {
    match serde_json::from_str::<Value>(stdout) {
        Ok(value) => value
            .get("loggedIn")
            .and_then(Value::as_bool)
            .unwrap_or(success),
        Err(_) => success,
    }
}

struct Output {
    success: bool,
    stdout: String,
}

async fn run(path: &Path, args: &[&str], within: Duration) -> Result<Output, String> {
    let mut command = command(path);
    command.args(args).stderr(Stdio::null());
    let output = tokio::time::timeout(within, command.output())
        .await
        .map_err(|_| "Claude Code did not answer in the time limit.".to_owned())?
        .map_err(|error| format!("Irori could not start Claude Code: {error}"))?;
    Ok(Output {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    })
}

/// What a question to Claude Code needs.
#[derive(Debug, Clone)]
pub struct Settings {
    pub path: PathBuf,
    pub model: String,
    pub effort: String,
    /// An empty folder of Irori's to run in, so no project's own Claude Code settings or
    /// CLAUDE.md are picked up.
    pub work_dir: PathBuf,
}

/// The few words Claude Code is given as its system prompt. Everything else goes in the prompt
/// that follows, so it is not on a command line other people on the machine can read.
const SYSTEM: &str = "You are the assistant built into Irori, a home automation system. \
    Follow the instructions at the start of the message.";

/// One question being answered. Dropping it stops Claude Code.
pub struct Run {
    child: Child,
    lines: tokio::io::Lines<BufReader<ChildStdout>>,
    errors: Option<tokio::task::JoinHandle<String>>,
    streamed: bool,
    over: bool,
}

/// What Claude Code said, one step at a time.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Text(String),
    /// The answer stopped at its length limit (`stop_reason: max_tokens`).
    CutOff,
    Done {
        /// The words of the whole answer, for when none were streamed.
        text: String,
        failed: bool,
        /// Whether the answer stopped at its length limit rather than because it was done.
        cut_off: bool,
        /// Tokens read and written, as Claude Code counted them.
        prompt: Option<u64>,
        output: Option<u64>,
    },
}

impl Run {
    pub async fn start(settings: &Settings, prompt: &str) -> Result<Run, String> {
        std::fs::create_dir_all(&settings.work_dir).map_err(|error| error.to_string())?;
        let mut command = command(&settings.path);
        command
            .current_dir(&settings.work_dir)
            .args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--no-session-persistence",
                "--disable-slash-commands",
                "--strict-mcp-config",
                "--setting-sources",
                "project",
                "--tools",
                "",
                "--system-prompt",
                SYSTEM,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if !settings.model.is_empty() {
            command.args(["--model", &settings.model]);
        }
        if !settings.effort.is_empty() {
            command.args(["--effort", &settings.effort]);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("Irori could not start Claude Code: {error}"))?;
        let mut stdin = child.stdin.take().ok_or("Claude Code has no input")?;
        let stdout = child.stdout.take().ok_or("Claude Code has no output")?;
        let mut stderr = child.stderr.take().ok_or("Claude Code has no errors")?;
        // What it complains of is kept, a little of it, so a failure can say why.
        let errors = tokio::spawn(async move {
            let mut said = Vec::new();
            let _ = (&mut stderr).take(8 * 1024).read_to_end(&mut said).await;
            let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
            String::from_utf8_lossy(&said).into_owned()
        });
        let prompt = prompt.to_owned();
        tokio::spawn(async move {
            let _ = stdin.write_all(prompt.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
        Ok(Run {
            child,
            lines: BufReader::new(stdout).lines(),
            errors: Some(errors),
            streamed: false,
            over: false,
        })
    }

    /// The next thing it said, or why it ended without finishing.
    pub async fn next(&mut self) -> Result<Option<Event>, String> {
        loop {
            if self.over {
                return Ok(None);
            }
            let Some(line) = self
                .lines
                .next_line()
                .await
                .map_err(|error| error.to_string())?
            else {
                self.over = true;
                let _ = self.child.wait().await;
                let said = match self.errors.take() {
                    Some(task) => task.await.unwrap_or_default(),
                    None => String::new(),
                };
                let said = said.trim();
                return Err(if said.is_empty() {
                    "Claude Code stopped before it gave an answer.".to_owned()
                } else {
                    format!("Claude Code stopped before it gave an answer: {said}")
                });
            };
            match parse_line(&line) {
                Some(Event::Text(text)) => {
                    self.streamed = true;
                    return Ok(Some(Event::Text(text)));
                }
                Some(Event::CutOff) => return Ok(Some(Event::CutOff)),
                Some(Event::Done {
                    text,
                    failed,
                    cut_off,
                    prompt,
                    output,
                }) => {
                    self.over = true;
                    let text = if self.streamed { String::new() } else { text };
                    return Ok(Some(Event::Done {
                        text,
                        failed,
                        cut_off,
                        prompt,
                        output,
                    }));
                }
                None => {}
            }
        }
    }
}

/// One line of Claude Code's `stream-json` output: the text it adds, or its end.
fn parse_line(line: &str) -> Option<Event> {
    let value: Value = serde_json::from_str(line).ok()?;
    match value.get("type")?.as_str()? {
        "stream_event" => {
            let event = value.get("event")?;
            if event.get("type")?.as_str()? == "message_delta" {
                let stop = event.get("delta")?.get("stop_reason")?.as_str()?;
                return (stop == "max_tokens").then_some(Event::CutOff);
            }
            if event.get("type")?.as_str()? != "content_block_delta" {
                return None;
            }
            let delta = event.get("delta")?;
            if delta.get("type")?.as_str()? != "text_delta" {
                return None;
            }
            let text = delta.get("text")?.as_str()?;
            (!text.is_empty()).then(|| Event::Text(text.to_owned()))
        }
        "result" => {
            let usage = value.get("usage");
            let count = |name: &str| usage?.get(name)?.as_u64();
            let read = [
                count("input_tokens"),
                count("cache_read_input_tokens"),
                count("cache_creation_input_tokens"),
            ];
            Some(Event::Done {
                text: value
                    .get("result")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                failed: value
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || value.get("subtype").and_then(Value::as_str) != Some("success"),
                cut_off: value.get("stop_reason").and_then(Value::as_str) == Some("max_tokens"),
                prompt: read
                    .iter()
                    .any(Option::is_some)
                    .then(|| read.iter().flatten().sum()),
                output: count("output_tokens"),
            })
        }
        _ => None,
    }
}

/// How Irori's tools are put to Claude Code, which has none of them as its own.
pub fn tool_instructions(tools: &Value) -> String {
    let mut text = String::from(
        "You have no tools of your own here. You can ask Irori to run the tools below. To use \
         one, write a block on its own line, with the arguments as JSON:\n\
         <tool_call>{\"name\": \"read_flow\", \"arguments\": {\"id\": \"kettle\"}}</tool_call>\n\
         Write nothing after the last block. Irori runs each tool and replies with \
         <tool_result> blocks, and then you carry on. Every argument is given as a string. \
         Use only the names below, and ask for only what you need.\n\nTools:\n",
    );
    for tool in tools.as_array().into_iter().flatten() {
        let name = tool["name"].as_str().unwrap_or_default();
        text.push_str(&format!(
            "- {name}: {}\n",
            tool["description"].as_str().unwrap_or_default()
        ));
        let required: Vec<&str> = tool["input_schema"]["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if let Some(params) = tool["input_schema"]["properties"].as_object() {
            for (param, about) in params {
                text.push_str(&format!(
                    "    {param}{}: {}\n",
                    if required.contains(&param.as_str()) {
                        " (required)"
                    } else {
                        ""
                    },
                    about["description"].as_str().unwrap_or_default()
                ));
            }
        }
    }
    text
}

/// Turns what streams in into the words to show and the tool calls asked for. Words are shown
/// as they come, except from the first `<tool_call>` on, and except the end of what has come if
/// that could be the start of one.
#[derive(Default)]
pub struct Splitter {
    all: String,
    shown: usize,
}

impl Splitter {
    /// Adds `delta`; returns the words that are now safe to show.
    pub fn push(&mut self, delta: &str) -> String {
        self.all.push_str(delta);
        let end = match self.all.find(OPEN) {
            Some(at) => at,
            None => {
                // The longest end of the text that is the start of a tool call is held back.
                let held = (1..OPEN.len())
                    .rev()
                    .find(|n| self.all.len() >= *n && self.all.ends_with(&OPEN[..*n]))
                    .unwrap_or(0);
                self.all.len() - held
            }
        };
        if end <= self.shown {
            return String::new();
        }
        let said = self.all[self.shown..end].to_owned();
        self.shown = end;
        said
    }

    /// The end of the answer: any words still held back, and the calls it asked for. A block
    /// that is not a call Irori can read is shown as the words it is.
    pub fn finish(self) -> (String, Vec<ToolCall>) {
        let mut said = String::new();
        let mut calls = Vec::new();
        let mut rest = &self.all[self.shown.min(self.all.len())..];
        while let Some(start) = rest.find(OPEN) {
            said.push_str(&rest[..start]);
            let after = &rest[start + OPEN.len()..];
            let Some(end) = after.find(CLOSE) else {
                said.push_str(&rest[start..]);
                rest = "";
                break;
            };
            match call_from(&after[..end]) {
                Some(call) => calls.push(call),
                None => said.push_str(&rest[start..start + OPEN.len() + end + CLOSE.len()]),
            }
            rest = &after[end + CLOSE.len()..];
            // Whatever follows the last call is ignored, as the instructions say.
            if !calls.is_empty() && !rest.contains(OPEN) {
                rest = "";
            }
        }
        said.push_str(rest);
        (said, calls)
    }
}

static CALLS: AtomicU64 = AtomicU64::new(0);

fn call_from(body: &str) -> Option<ToolCall> {
    let value: Value = serde_json::from_str(body.trim()).ok()?;
    let name = value.get("name")?.as_str()?.to_owned();
    let mut arguments = serde_json::Map::new();
    match value.get("arguments") {
        Some(Value::Object(given)) => {
            for (key, value) in given {
                // Tools take strings. A number, or JSON where JSON was asked for, is sent as the
                // text it is.
                let text = match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                arguments.insert(key.clone(), Value::String(text));
            }
        }
        Some(Value::Null) | None => {}
        Some(_) => return None,
    }
    Some(ToolCall {
        id: format!("claude-{}", CALLS.fetch_add(1, Ordering::Relaxed)),
        name,
        arguments: Value::Object(arguments).to_string(),
    })
}

/// The steps Settings shows before anything is installed. They are what [`install`] does.
pub fn install_steps() -> Vec<String> {
    vec![
        format!("Irori downloads the Anthropic installer script from {INSTALL_URL}."),
        "Irori runs the script with bash. The script installs Claude Code in the .local/bin \
         folder of the Irori user account. Administrator rights are not necessary."
            .to_owned(),
    ]
}

/// Whether Irori can install Claude Code here: Anthropic's installer is a shell script.
pub fn can_install() -> bool {
    cfg!(unix)
}

/// Installs Claude Code with Anthropic's installer. `report` hears each line it prints.
/// This is only run after the person has seen [`install_steps`] and chosen to go ahead.
pub async fn install(
    work_dir: &Path,
    report: &mut (dyn FnMut(String) + Send),
) -> Result<(), String> {
    if !can_install() {
        return Err(
            "Irori can install Claude Code only on macOS and Linux. Obey the \
                    instructions at https://code.claude.com/docs/en/setup."
                .to_owned(),
        );
    }
    static INSTALLING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let Ok(_only_one) = INSTALLING.try_lock() else {
        return Err("Irori is installing Claude Code already. Wait until it stops.".to_owned());
    };
    install_from(INSTALL_URL, work_dir, report).await?;
    if locate().is_none() {
        return Err(
            "The installer stopped without an error, but Irori cannot find Claude \
                    Code. If IRORI_CLAUDE_PATH is set, make sure that it points to the \
                    installed program."
                .to_owned(),
        );
    }
    Ok(())
}

async fn install_from(
    url: &str,
    work_dir: &Path,
    report: &mut (dyn FnMut(String) + Send),
) -> Result<(), String> {
    report("Irori downloads the installer".to_owned());
    let client = reqwest::Client::builder()
        // What is downloaded is run, so a redirect must not take it to plain HTTP. (The tests
        // serve their own script over HTTP.)
        .https_only(url.starts_with("https://"))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|error| error.to_string())?;
    let script = client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| "Irori could not download the Anthropic installer.".to_owned())?
        .bytes()
        .await
        .map_err(|_| "Irori could not download the Anthropic installer.".to_owned())?;
    if script.is_empty() || script.len() > 2 * 1024 * 1024 {
        return Err(
            "The downloaded Anthropic installer does not have the size of a script.".to_owned(),
        );
    }
    std::fs::create_dir_all(work_dir).map_err(|error| error.to_string())?;
    let file = work_dir.join("install.sh");
    std::fs::write(&file, &script).map_err(|error| error.to_string())?;
    report("Irori runs the installer".to_owned());
    let result = run_script(&file, work_dir, report).await;
    let _ = std::fs::remove_file(&file);
    forget();
    result
}

async fn run_script(
    file: &Path,
    work_dir: &Path,
    report: &mut (dyn FnMut(String) + Send),
) -> Result<(), String> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("exec bash \"$1\" 2>&1")
        .arg("sh")
        .arg(file)
        .current_dir(work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("Irori could not start the installer: {error}"))?;
    let stdout = child.stdout.take().ok_or("The installer has no output")?;
    let mut output = BufReader::new(stdout);
    let mut bytes = Vec::new();
    let mut tail = std::collections::VecDeque::new();
    let finished = tokio::time::timeout(Duration::from_secs(600), async {
        // As bytes: a progress bar need not be UTF-8, and a line that stops the reading would
        // leave the installer waiting on a full pipe.
        while output
            .read_until(b'\n', &mut bytes)
            .await
            .is_ok_and(|read| read > 0)
        {
            let line = String::from_utf8_lossy(&bytes).trim().to_owned();
            bytes.clear();
            if line.is_empty() {
                continue;
            }
            report(line.clone());
            tail.push_back(line);
            if tail.len() > 5 {
                tail.pop_front();
            }
        }
        child.wait().await
    })
    .await;
    match finished {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(_) => Err(format!(
            "The installer failed: {}",
            tail.into_iter().collect::<Vec<_>>().join(" ")
        )),
        Err(_) => Err("Irori stopped the installer after ten minutes.".to_owned()),
    }
}

/// The text of a conversation as Claude Code is handed it: `system` first, then what has been
/// said so far, oldest first, in plain tagged blocks.
pub fn prompt(system: &str, tools: Option<&Value>, said: &[(&str, String)]) -> String {
    let mut text = format!("{system}\n");
    if let Some(tools) = tools {
        text.push_str(&tool_instructions(tools));
    }
    text.push_str("\nThe conversation so far, oldest first:\n");
    for (who, body) in said {
        text.push_str(&format!("\n<{who}>\n{body}\n</{who}>\n"));
    }
    text.push_str("\nWrite the assistant's next message.\n");
    text
}

/// A JSON stand-in for an item of the conversation, for tests that don't need the whole of it.
#[cfg(test)]
pub fn sample_tools() -> Value {
    serde_json::json!([{
        "name": "read_flow",
        "description": "Reads one flow.",
        "input_schema": {
            "type": "object",
            "properties": { "id": { "type": "string", "description": "The flow's id." } },
            "required": ["id"]
        }
    }])
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt as _;

    /// A stand-in `claude` that says `version`, whose login is `login` (`in` or `out`), and
    /// that answers a question with what `script` prints.
    fn stand_in(dir: &Path, version: &str, login: &str, script: &str) -> PathBuf {
        let path = dir.join("claude");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                 --version) echo '{version} (Claude Code)' ;;\n\
                 auth) if [ '{login}' = in ]; then echo '{{\"loggedIn\":true}}'; \
                       else echo '{{\"loggedIn\":false}}'; exit 1; fi ;;\n\
                 -p) cat >\"$0.prompt\"; echo \"$@\" >\"$0.args\"\n{script}\n ;;\n\
                 esac\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[tokio::test]
    async fn reads_what_the_install_is() {
        let dir = tempfile::tempdir().unwrap();
        let ready = stand_in(dir.path(), "2.1.312", "in", "");
        let check = inspect_at(&ready, true).await;
        assert_eq!(check.health, Health::Ready);
        assert_eq!(check.version.as_deref(), Some("2.1.312"));
        assert_eq!(inspect_at(&ready, false).await.health, Health::Installed);

        let out = stand_in(dir.path(), "2.1.312", "out", "");
        assert_eq!(inspect_at(&out, true).await.health, Health::NotSignedIn);

        let old = stand_in(dir.path(), "2.0.9", "in", "");
        assert_eq!(inspect_at(&old, true).await.health, Health::TooOld);

        let odd = stand_in(dir.path(), "soon", "in", "");
        assert!(matches!(
            inspect_at(&odd, true).await.health,
            Health::Broken(_)
        ));
    }

    #[test]
    fn a_reading_that_does_not_ask_keeps_the_last_sign_in_answer() {
        let check = |health: Health, version: &str| Check {
            health,
            version: Some(version.to_owned()),
            path: Some(PathBuf::from("/nowhere/claude-for-remember")),
        };
        remember(&mut check(Health::Ready, "2.1.312"), true);
        let mut later = check(Health::Installed, "2.1.312");
        remember(&mut later, false);
        assert_eq!(later.health, Health::Ready);
        // A new version is a new program: its sign-in has not been looked at.
        let mut updated = check(Health::Installed, "2.1.400");
        remember(&mut updated, false);
        assert_eq!(updated.health, Health::Installed);
        forget_login();
    }

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(parse_version("2.1.312"), Some([2, 1, 312]));
        assert_eq!(parse_version("2.1.9-beta"), Some([2, 1, 9]));
        assert!(parse_version("2.1").is_none());
        assert!([2, 1, 9] < MIN_VERSION && [2, 2, 0] > MIN_VERSION);
    }

    #[test]
    fn a_login_is_read_from_the_json_or_the_exit_status() {
        assert!(signed_in(true, "{\"loggedIn\":true}"));
        assert!(!signed_in(true, "{\"loggedIn\":false}"));
        assert!(signed_in(true, "logged in"));
        assert!(!signed_in(false, "not logged in"));
    }

    #[tokio::test]
    async fn streams_the_words_and_counts() {
        let dir = tempfile::tempdir().unwrap();
        let script = r#"
echo '{"type":"system","subtype":"init"}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hm"}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"The "}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"hall."}}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"The hall.","usage":{"input_tokens":10,"cache_read_input_tokens":5,"output_tokens":3}}'
"#;
        let path = stand_in(dir.path(), "2.1.312", "in", script);
        let settings = Settings {
            path: path.clone(),
            model: "sonnet".into(),
            effort: "high".into(),
            work_dir: dir.path().join("work"),
        };
        let mut run = Run::start(&settings, "the whole prompt").await.unwrap();
        let mut words = String::new();
        let mut done = None;
        while let Some(event) = run.next().await.unwrap() {
            match event {
                Event::Text(text) => words.push_str(&text),
                end => done = Some(end),
            }
        }
        assert_eq!(words, "The hall.");
        assert_eq!(
            done,
            Some(Event::Done {
                text: String::new(),
                failed: false,
                cut_off: false,
                prompt: Some(15),
                output: Some(3)
            })
        );
        // The question went in on standard input, not on the command line.
        let args = std::fs::read_to_string(dir.path().join("claude.args")).unwrap();
        assert!(!args.contains("the whole prompt"));
        assert!(args.contains("--tools") && args.contains("--model sonnet"));
        assert!(args.contains("--effort high") && args.contains("--no-session-persistence"));
        let prompt = std::fs::read_to_string(dir.path().join("claude.prompt")).unwrap();
        assert_eq!(prompt, "the whole prompt");
    }

    #[tokio::test]
    async fn a_program_that_dies_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let path = stand_in(
            dir.path(),
            "2.1.312",
            "in",
            "echo 'not signed in' >&2; exit 1",
        );
        let settings = Settings {
            path,
            model: String::new(),
            effort: String::new(),
            work_dir: dir.path().join("work"),
        };
        let mut run = Run::start(&settings, "hi").await.unwrap();
        let error = run.next().await.unwrap_err();
        assert!(error.contains("not signed in"), "{error}");
    }

    #[tokio::test]
    async fn installs_with_a_script_it_was_given() {
        use tokio::io::AsyncWriteExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/install.sh", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buffer).await;
            let body = "echo installing\necho done\n";
            let _ = socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
        });
        let dir = tempfile::tempdir().unwrap();
        let mut heard = Vec::new();
        install_from(&url, dir.path(), &mut |line| heard.push(line))
            .await
            .unwrap();
        assert!(heard.contains(&"installing".to_owned()) && heard.contains(&"done".to_owned()));
        assert!(!dir.path().join("install.sh").exists());
    }

    #[tokio::test]
    async fn a_failed_installer_says_what_it_printed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("install.sh");
        std::fs::write(&file, "echo no space left\nexit 3\n").unwrap();
        let error = run_script(&file, dir.path(), &mut |_| {})
            .await
            .unwrap_err();
        assert!(error.contains("no space left"), "{error}");
    }

    fn words(parts: &[&str]) -> (String, String, Vec<ToolCall>) {
        let mut splitter = Splitter::default();
        let streamed: String = parts.iter().map(|part| splitter.push(part)).collect();
        let (rest, calls) = splitter.finish();
        (streamed, rest, calls)
    }

    #[test]
    fn plain_words_stream_through() {
        let (streamed, rest, calls) = words(&["It is ", "on."]);
        assert_eq!(format!("{streamed}{rest}"), "It is on.");
        assert!(calls.is_empty());
    }

    #[test]
    fn a_tool_call_is_held_back_however_it_is_cut() {
        let (streamed, rest, calls) = words(&[
            "Let me look.\n<tool",
            "_call>{\"name\":\"read_flow\",",
            "\"arguments\":{\"id\":\"kettle\",\"n\":3}}</tool",
            "_call>",
        ]);
        assert_eq!(format!("{streamed}{rest}"), "Let me look.\n");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_flow");
        let arguments: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(arguments, json!({"id": "kettle", "n": "3"}));
    }

    #[test]
    fn a_less_than_sign_is_not_lost() {
        let (streamed, rest, _) = words(&["a <", " b"]);
        assert_eq!(format!("{streamed}{rest}"), "a < b");
    }

    #[test]
    fn a_block_that_is_not_a_call_is_shown() {
        let (streamed, rest, calls) = words(&["x <tool_call>not json</tool_call> y"]);
        assert!(calls.is_empty());
        assert_eq!(
            format!("{streamed}{rest}"),
            "x <tool_call>not json</tool_call> y"
        );
    }

    #[test]
    fn two_calls_are_two_calls() {
        let (_, _, calls) = words(&[
            "<tool_call>{\"name\":\"a\"}</tool_call>\n<tool_call>{\"name\":\"b\",\"arguments\":{}}</tool_call>",
        ]);
        assert_eq!(
            calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_ne!(calls[0].id, calls[1].id);
    }

    #[test]
    fn the_prompt_has_the_tools_and_what_was_said() {
        let text = prompt(
            "Be brief.",
            Some(&sample_tools()),
            &[("user", "Hi".into()), ("assistant", "Hello".into())],
        );
        assert!(text.starts_with("Be brief."));
        assert!(text.contains("- read_flow: Reads one flow."));
        assert!(text.contains("id (required): The flow's id."));
        assert!(text.contains("<user>\nHi\n</user>"));
    }

    #[test]
    fn an_answer_stopped_at_its_length_limit_is_told() {
        let delta = r#"{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"max_tokens"}}}"#;
        assert_eq!(parse_line(delta), Some(Event::CutOff));
        let done = r#"{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"}}}"#;
        assert_eq!(parse_line(done), None);
        let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"","stop_reason":"max_tokens"}"#;
        assert!(matches!(
            parse_line(result),
            Some(Event::Done {
                cut_off: true,
                failed: false,
                ..
            })
        ));
    }
}
