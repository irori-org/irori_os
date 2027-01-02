//! The keys that open the assistant, the same in the shell and in an extension's page. A page's
//! frame keeps its keys to itself, so the page listens for them and tells the shell.

/// As `aria-keyshortcuts` names them.
pub const ARIA: &str = "Control+K Meta+K";

/// As a person reads them.
pub fn hint() -> &'static str {
    if mac() { "⌘K" } else { "Ctrl K" }
}

/// Whether `event` is the keys that open the assistant, pressed and not held down.
pub fn asks(event: &web_sys::KeyboardEvent) -> bool {
    let held = (
        event.ctrl_key(),
        event.meta_key(),
        event.alt_key() || event.shift_key(),
    );
    !event.repeat() && is_ask(mac(), &event.key(), &event.code(), held)
}

/// `held` is Ctrl, ⌘, and either of Alt and Shift. `code` is the key's place on the keyboard,
/// which decides where its letter isn't Latin.
pub fn is_ask(mac: bool, key: &str, code: &str, held: (bool, bool, bool)) -> bool {
    let wanted = if mac {
        (false, true, false)
    } else {
        (true, false, false)
    };
    let letter = key.eq_ignore_ascii_case("k") || (!key.is_ascii() && code == "KeyK");
    held == wanted && letter
}

fn mac() -> bool {
    web_sys::window()
        .and_then(|window| window.navigator().platform().ok())
        .is_some_and(|platform| platform.starts_with("Mac") || platform.starts_with("iP"))
}
