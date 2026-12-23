//! A terminal in a window of the page: a shell on the machine Irori runs on.
//!
//! [`TerminalButton`] is all another part of the page needs. It asks for the password, gets a
//! ticket (`POST /api/terminal`), then talks to the shell over `/api/terminal/ws`. The screen is
//! worked out here by `vt100` and drawn as lines of styled text.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use gloo_net::websocket::Message;
use gloo_net::websocket::futures::WebSocket;
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use web_sys::wasm_bindgen::JsCast as _;

use crate::api;
use crate::modal::Modal;

type Keys = futures_channel::mpsc::UnboundedSender<Message>;

/// Lines kept above the screen.
const SCROLLBACK: usize = 2000;

/// The terminal that is asked for. The app keeps it and draws its window ([`TerminalWindow`]),
/// so that a part of a page that is drawn again does not end a running shell.
#[derive(Clone, Copy)]
pub struct Terminals(pub RwSignal<Option<Asked>>);

#[derive(Clone)]
pub struct Asked {
    command: Option<String>,
    on_close: Option<Callback<()>>,
}

/// A button that opens the terminal. With `command`, that text is typed into the shell for the
/// person, who presses Enter to run it.
#[component]
pub fn TerminalButton(
    #[prop(into)] label: String,
    #[prop(into, optional)] command: Option<String>,
    /// Told when the window closes, to look again at what the person may have changed.
    #[prop(into, optional)]
    on_close: Option<Callback<()>>,
) -> impl IntoView {
    let terminals = expect_context::<Terminals>();
    let asked = Asked { command, on_close };
    view! {
        <button type="button" class="quiet-button"
            on:click=move |_| terminals.0.set(Some(asked.clone()))>
            {label}
        </button>
    }
}

/// The terminal's window, once for the whole app.
#[component]
pub fn TerminalWindow() -> impl IntoView {
    let terminals = expect_context::<Terminals>();
    view! {
        {move || terminals.0.get().map(|asked| {
            let on_close = asked.on_close;
            let close = Callback::new(move |()| {
                terminals.0.set(None);
                // Gone already when the button's part of the page has changed since.
                if let Some(on_close) = on_close {
                    on_close.try_run(());
                }
            });
            view! {
                <Modal title="Terminal".to_owned() on_close=close wide=true stays=true>
                    <Terminal command=asked.command />
                </Modal>
            }
        })}
    }
}

#[component]
fn Terminal(command: Option<String>) -> impl IntoView {
    let ticket = RwSignal::new(None::<String>);
    let password = RwSignal::new(String::new());
    let problem = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let ask = move || {
        busy.set(true);
        problem.set(None);
        let typed = password.get_untracked();
        spawn_local(async move {
            let answer = api::terminal_ticket(&typed).await;
            busy.try_set(false);
            match answer {
                Ok(given) => {
                    password.try_set(String::new());
                    ticket.try_set(Some(given));
                }
                Err(reason) => {
                    problem.try_set(Some(reason));
                }
            }
        });
    };
    let command = StoredValue::new(command);
    view! {
        {move || match ticket.get() {
            Some(given) => view! {
                <Screen ticket=given command=command.get_value() />
            }.into_any(),
            None => view! {
                <form class="terminal-gate" on:submit=move |event: ev::SubmitEvent| {
                    event.prevent_default();
                    ask();
                }>
                    <p class="muted small">
                        "This terminal is a shell on the machine that Irori runs on. A command here \
                         can change or delete anything that the Irori user account can change. \
                         Type your password to open it."
                    </p>
                    <label>
                        <span>"PASSWORD"</span>
                        <input type="password" autocomplete="current-password" required
                            prop:value=move || password.get()
                            on:input=move |event| password.set(event_target_value(&event)) />
                    </label>
                    {move || problem.get().map(|why| view! {
                        <p class="assistant-detail" role="alert">{why}</p>
                    })}
                    <div class="assistant-actions end">
                        <button type="submit" class="primary" disabled=move || busy.get()>
                            "Open terminal"
                        </button>
                    </div>
                </form>
            }.into_any(),
        }}
    }
}

/// One run of cells that look the same.
#[derive(Clone, PartialEq)]
struct Run {
    text: String,
    style: String,
    cursor: bool,
}

/// What is drawn: the rows, and the last web address on the screen.
#[derive(Clone, Default, PartialEq)]
struct Drawn {
    rows: Vec<Vec<Run>>,
    link: Option<String>,
}

fn color(color: vt100::Color) -> Option<String> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(n @ 0..=15) => Some(format!("var(--term-{n})")),
        vt100::Color::Idx(n @ 232..) => {
            let level = 8 + (n - 232) * 10;
            Some(format!("rgb({level},{level},{level})"))
        }
        vt100::Color::Idx(n) => {
            let n = n - 16;
            let part = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Some(format!(
                "rgb({},{},{})",
                part(n / 36),
                part(n / 6 % 6),
                part(n % 6)
            ))
        }
        vt100::Color::Rgb(r, g, b) => Some(format!("rgb({r},{g},{b})")),
    }
}

fn style_of(cell: &vt100::Cell) -> String {
    let mut front = color(cell.fgcolor());
    let mut back = color(cell.bgcolor());
    if cell.inverse() {
        (front, back) = (
            Some(back.unwrap_or_else(|| "var(--term-bg)".to_owned())),
            Some(front.unwrap_or_else(|| "var(--term-fg)".to_owned())),
        );
    }
    let mut style = String::new();
    if let Some(front) = front {
        style.push_str(&format!("color:{front};"));
    }
    if let Some(back) = back {
        style.push_str(&format!("background:{back};"));
    }
    if cell.bold() {
        style.push_str("font-weight:600;");
    }
    if cell.dim() {
        style.push_str("opacity:.65;");
    }
    if cell.italic() {
        style.push_str("font-style:italic;");
    }
    if cell.underline() {
        style.push_str("text-decoration:underline;");
    }
    style
}

/// The last `http` address in the text, with rows that wrap joined first, because a long
/// sign-in address takes several rows and can't be copied well from them.
fn last_link(screen: &vt100::Screen) -> Option<String> {
    let (rows, cols) = screen.size();
    let mut text = String::new();
    for (row, line) in screen.rows(0, cols).enumerate().take(usize::from(rows)) {
        text.push_str(&line);
        if !screen.row_wrapped(u16::try_from(row).unwrap_or(u16::MAX)) {
            text.push('\n');
        }
    }
    text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
        .rfind(|word| word.starts_with("https://") || word.starts_with("http://"))
        .map(|word| word.trim_end_matches(['.', ',', ')']).to_owned())
}

fn draw(screen: &vt100::Screen) -> Drawn {
    let (rows, cols) = screen.size();
    let (at_row, at_col) = screen.cursor_position();
    let show_cursor = !screen.hide_cursor() && screen.scrollback() == 0;
    let mut drawn = Vec::with_capacity(usize::from(rows));
    for row in 0..rows {
        let mut line: Vec<Run> = Vec::new();
        for col in 0..cols {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let text = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            let style = style_of(cell);
            let cursor = show_cursor && row == at_row && col == at_col;
            match line.last_mut() {
                Some(run) if !cursor && !run.cursor && run.style == style => {
                    run.text.push_str(text);
                }
                _ => line.push(Run {
                    text: text.to_owned(),
                    style,
                    cursor,
                }),
            }
        }
        drawn.push(line);
    }
    Drawn {
        rows: drawn,
        link: last_link(screen),
    }
}

/// The bytes a key sends, or `None` for a key the browser is left to handle: a character (it
/// arrives as input), or one of the browser's own shortcuts.
fn bytes_of(event: &ev::KeyboardEvent, application_cursor: bool) -> Option<Vec<u8>> {
    // The Command key, and Ctrl+Shift, are the browser's: copy, paste, new tab.
    if event.meta_key() || (event.ctrl_key() && event.shift_key()) {
        return None;
    }
    let key = event.key();
    let arrow = |letter: char| {
        let lead = if application_cursor { 'O' } else { '[' };
        format!("\x1b{lead}{letter}")
    };
    let sent = match key.as_str() {
        "Enter" => "\r".to_owned(),
        "Backspace" => "\x7f".to_owned(),
        "Tab" if event.shift_key() => "\x1b[Z".to_owned(),
        "Tab" => "\t".to_owned(),
        "Escape" => "\x1b".to_owned(),
        "ArrowUp" => arrow('A'),
        "ArrowDown" => arrow('B'),
        "ArrowRight" => arrow('C'),
        "ArrowLeft" => arrow('D'),
        "Home" => "\x1b[H".to_owned(),
        "End" => "\x1b[F".to_owned(),
        "Delete" => "\x1b[3~".to_owned(),
        "PageUp" => "\x1b[5~".to_owned(),
        "PageDown" => "\x1b[6~".to_owned(),
        _ => {
            let mut chars = key.chars();
            let (Some(one), None) = (chars.next(), chars.next()) else {
                return None;
            };
            if event.ctrl_key() && !event.alt_key() {
                let code = match one.to_ascii_lowercase() {
                    letter @ 'a'..='z' => letter as u8 - b'a' + 1,
                    ' ' => 0,
                    '[' => 27,
                    '\\' => 28,
                    ']' => 29,
                    _ => return None,
                };
                return Some(vec![code]);
            }
            return None;
        }
    };
    Some(sent.into_bytes())
}

/// The size of the box in characters.
fn fit(screen: &web_sys::Element, ruler: &web_sys::Element) -> (u16, u16) {
    let ten = ruler.get_bounding_client_rect();
    let (wide, high) = (ten.width() / 10.0, ten.height());
    if wide <= 0.0 || high <= 0.0 {
        return (80, 24);
    }
    // The padding of `.terminal-screen`, both sides.
    let cols = (f64::from(screen.client_width()) - 20.0) / wide;
    let rows = (f64::from(screen.client_height()) - 16.0) / high;
    (
        cols.clamp(20.0, 300.0) as u16,
        rows.clamp(5.0, 100.0) as u16,
    )
}

#[component]
fn Screen(ticket: String, command: Option<String>) -> impl IntoView {
    let parser = Rc::new(RefCell::new(vt100::Parser::new(24, 80, SCROLLBACK)));
    let drawn = RwSignal::new(Drawn::default());
    let ended = RwSignal::new(None::<String>);
    // Whether the last copy worked, for two seconds after it.
    let copied = RwSignal::new(None::<bool>);
    let keys = StoredValue::new_local(None::<Keys>);
    let size = StoredValue::new((0u16, 0u16));
    let scrolled = StoredValue::new(0usize);
    let box_ref = NodeRef::<leptos::html::Div>::new();
    let ruler = NodeRef::<leptos::html::Span>::new();
    let input = NodeRef::<leptos::html::Textarea>::new();

    // Output can come in many small pieces; the screen is drawn once for the lot of them.
    let waiting = StoredValue::new(false);
    let redraw = {
        let parser = parser.clone();
        StoredValue::new_local(Rc::new(move || {
            if waiting.try_get_value() != Some(false) {
                return;
            }
            waiting.set_value(true);
            let parser = parser.clone();
            set_timeout(
                move || {
                    if waiting.try_set_value(false).is_none() {
                        drawn.try_set(draw(parser.borrow().screen()));
                    }
                },
                Duration::from_millis(16),
            );
        }) as Rc<dyn Fn()>)
    };
    let redraw = move || {
        if let Some(redraw) = redraw.try_get_value() {
            redraw();
        }
    };

    let send = move |message: Message| {
        keys.try_with_value(|keys| {
            if let Some(keys) = keys {
                let _ = keys.unbounded_send(message);
            }
        });
    };

    let resize = move || {
        let (Some(screen), Some(ruler)) = (box_ref.get_untracked(), ruler.get_untracked()) else {
            return None;
        };
        let now = fit(&screen, &ruler);
        if size.try_get_value() == Some(now) {
            return None;
        }
        size.set_value(now);
        Some(now)
    };

    {
        let parser = parser.clone();
        let started = StoredValue::new(false);
        Effect::new(move |_| {
            if box_ref.get().is_none() || ruler.get().is_none() || started.get_value() {
                return;
            }
            started.set_value(true);
            let (cols, rows) = resize().unwrap_or((80, 24));
            parser.borrow_mut().screen_mut().set_size(rows, cols);
            let start = serde_json::json!({ "ticket": ticket, "cols": cols, "rows": rows });
            let location = window().location();
            let scheme = match location.protocol().as_deref() {
                Ok("https:") => "wss:",
                _ => "ws:",
            };
            let url = format!(
                "{scheme}//{}/api/terminal/ws",
                location.host().unwrap_or_default()
            );
            let socket = match WebSocket::open(&url) {
                Ok(socket) => socket,
                Err(error) => {
                    leptos::logging::error!("{error}");
                    ended.set(Some("Irori could not open the terminal.".to_owned()));
                    return;
                }
            };
            let (sender, receiver) = futures_channel::mpsc::unbounded::<Message>();
            let _ = sender.unbounded_send(Message::Text(start.to_string()));
            keys.set_value(Some(sender));
            if let Some(input) = input.get_untracked() {
                let _ = input.focus();
            }

            let (mut sink, stream) = socket.split();
            let parser = parser.clone();
            let command = command.clone();
            spawn_local(async move {
                enum Turn {
                    Out(Option<Message>),
                    In(Option<Result<Message, gloo_net::websocket::WebSocketError>>),
                }
                // `None` from the page's side means the window has closed.
                let out = receiver
                    .map(|message| Turn::Out(Some(message)))
                    .chain(futures_util::stream::iter([Turn::Out(None)]));
                let from_shell = stream
                    .map(|message| Turn::In(Some(message)))
                    .chain(futures_util::stream::iter([Turn::In(None)]));
                let mut turns = futures_util::stream::select(out, from_shell);
                let mut command = command;
                while let Some(turn) = turns.next().await {
                    match turn {
                        Turn::Out(Some(message)) => {
                            if sink.send(message).await.is_err() {
                                break;
                            }
                        }
                        Turn::Out(None) => break,
                        Turn::In(Some(Ok(Message::Bytes(bytes)))) => {
                            parser.borrow_mut().process(&bytes);
                            redraw();
                            // The shell has spoken, so it is there to be typed at.
                            if let Some(command) = command.take() {
                                set_timeout(
                                    move || send(Message::Bytes(command.into_bytes())),
                                    Duration::from_millis(400),
                                );
                            }
                        }
                        Turn::In(Some(Ok(Message::Text(text)))) => {
                            let said: serde_json::Value =
                                serde_json::from_str(&text).unwrap_or_default();
                            if let Some(error) = said["error"].as_str() {
                                ended.try_set(Some(error.to_owned()));
                            } else if said.get("exit").is_some()
                                && ended.try_get_untracked() == Some(None)
                            {
                                ended.try_set(Some("The shell has stopped.".to_owned()));
                            }
                        }
                        Turn::In(_) => {
                            if ended.try_get_untracked() == Some(None) {
                                ended.try_set(Some("The terminal is closed.".to_owned()));
                            }
                            break;
                        }
                    }
                }
            });
        });
    }
    on_cleanup(move || keys.set_value(None));

    let resized = {
        let parser = parser.clone();
        window_event_listener(ev::resize, move |_| {
            if let Some((cols, rows)) = resize() {
                parser.borrow_mut().screen_mut().set_size(rows, cols);
                send(Message::Text(
                    serde_json::json!({ "cols": cols, "rows": rows }).to_string(),
                ));
                redraw();
            }
        })
    };
    on_cleanup(move || resized.remove());

    // Typing shows the newest lines again.
    let typed = {
        let parser = parser.clone();
        StoredValue::new_local(Rc::new(move |bytes: Vec<u8>| {
            if scrolled.get_value() != 0 {
                scrolled.set_value(0);
                parser.borrow_mut().screen_mut().set_scrollback(0);
                redraw();
            }
            send(Message::Bytes(bytes));
        }) as Rc<dyn Fn(Vec<u8>)>)
    };
    let type_in = move |bytes: Vec<u8>| {
        if let Some(typed) = typed.try_get_value() {
            typed(bytes);
        }
    };

    let keydown = {
        let parser = parser.clone();
        move |event: ev::KeyboardEvent| {
            // Every key stays in here: the window around must not take Escape or Tab.
            event.stop_propagation();
            let application = parser.borrow().screen().application_cursor();
            if let Some(bytes) = bytes_of(&event, application) {
                event.prevent_default();
                type_in(bytes);
            }
        }
    };
    let on_input = move |_| {
        let Some(input) = input.get_untracked() else {
            return;
        };
        let text = input.value();
        input.set_value("");
        if !text.is_empty() {
            type_in(text.into_bytes());
        }
    };
    let paste = {
        let parser = parser.clone();
        move |event: ev::Event| {
            event.prevent_default();
            let Some(text) = event
                .dyn_ref::<web_sys::ClipboardEvent>()
                .and_then(web_sys::ClipboardEvent::clipboard_data)
                .and_then(|data| data.get_data("text/plain").ok())
            else {
                return;
            };
            let mut text = text.replace("\r\n", "\r").replace('\n', "\r");
            if parser.borrow().screen().bracketed_paste() {
                // A paste can't end its own brackets and have the rest run.
                text = format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""));
            }
            type_in(text.into_bytes());
        }
    };
    let wheel = {
        let parser = parser.clone();
        move |event: ev::WheelEvent| {
            event.prevent_default();
            let step = if event.delta_y() < 0.0 { 3isize } else { -3 };
            let wanted = scrolled.get_value().saturating_add_signed(step);
            let mut parser = parser.borrow_mut();
            parser.screen_mut().set_scrollback(wanted);
            scrolled.set_value(parser.screen().scrollback());
            drop(parser);
            redraw();
        }
    };
    // A click puts the keys in the terminal, unless it was a drag that chose some text.
    let click = move |_| {
        let chose = window()
            .get_selection()
            .ok()
            .flatten()
            .is_some_and(|selection| !selection.is_collapsed());
        if !chose && let Some(input) = input.get_untracked() {
            let _ = input.focus();
        }
    };
    let link = Memo::new(move |_| drawn.with(|drawn| drawn.link.clone()));

    view! {
        <div class="terminal" on:keydown=keydown>
            <div class="terminal-screen" tabindex="-1" node_ref=box_ref
                on:click=click on:wheel=wheel>
                <span class="terminal-ruler" node_ref=ruler aria-hidden="true">"0000000000"</span>
                <textarea class="terminal-input" node_ref=input aria-label="Terminal input"
                    autocomplete="off" autocapitalize="off" spellcheck="false"
                    on:input=on_input on:paste=move |event| paste(event.into())></textarea>
                {move || drawn.with(|drawn| drawn.rows.iter().map(|line| view! {
                    <div class="terminal-row">
                        {line.iter().map(|run| view! {
                            <span class:terminal-cursor=run.cursor style=run.style.clone()>
                                {run.text.clone()}
                            </span>
                        }).collect_view()}
                    </div>
                }).collect_view())}
            </div>
            {move || link.get().map(|address| {
                let copy = address.clone();
                view! {
                    <div class="terminal-link">
                        <a href=address.clone() target="_blank" rel="noopener noreferrer">
                            "Open the link"
                        </a>
                        <button type="button" class="quiet-button" on:click=move |_| {
                            let copy = copy.clone();
                            // Irori's own copy, which works over plain HTTP too and says so
                            // when the browser refuses.
                            spawn_local(async move {
                                copied.try_set(Some(
                                    crate::log_window::write_to_clipboard(&copy).await,
                                ));
                                set_timeout(
                                    move || { copied.try_set(None); },
                                    Duration::from_secs(2),
                                );
                            });
                        }>
                            {move || match copied.get() {
                                Some(true) => "Copied",
                                Some(false) => "Copy failed: the browser denied clipboard access",
                                None => "Copy the link",
                            }}
                        </button>
                        <span class="muted small">{address}</span>
                    </div>
                }
            })}
            <p class="muted small" aria-live="polite">
                {move || ended.get().unwrap_or_else(|| {
                    "Press Enter to run a command. Close this window to end the shell.".to_owned()
                })}
            </p>
        </div>
    }
}
