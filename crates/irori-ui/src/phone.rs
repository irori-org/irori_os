//! Whether the page is laid out for a phone.

use leptos::ev;
use leptos::prelude::*;

/// The screens laid out for a phone: the same width as the page's own rules (`index.html`).
const PHONE: &str = "(max-width: 720px)";

/// Whether the window is as narrow as a phone, kept up to date while the page that asked is
/// shown. For what is drawn differently there; what only looks different is the stylesheet's.
pub fn narrow() -> RwSignal<bool> {
    let phone = RwSignal::new(crate::app_frame::media(PHONE));
    let resized = window_event_listener(ev::resize, move |_| {
        let now = crate::app_frame::media(PHONE);
        if phone.get_untracked() != now {
            phone.set(now);
        }
    });
    on_cleanup(move || resized.remove());
    phone
}
