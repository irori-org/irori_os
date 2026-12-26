//! A QR code for a phone to scan, drawn in the page: what it holds may let whoever reads it sign
//! in, so no other service is asked to draw it.

use leptos::prelude::*;
use qrcodegen::{QrCode, QrCodeEcc};

/// The empty border a reader needs around a code, in modules.
const BORDER: i32 = 4;

/// The dark modules as an SVG path, and the code's width with its border. `None` when `text` is
/// too long for a code.
fn path(text: &str) -> Option<(String, i32)> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    let mut path = String::new();
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                path.push_str(&format!("M{},{}h1v1h-1z", x + BORDER, y + BORDER));
            }
        }
    }
    Some((path, code.size() + 2 * BORDER))
}

/// The code, black on white in either theme: a dark one on a light page is what readers expect.
pub fn view(text: &str) -> AnyView {
    match path(text) {
        Some((path, size)) => view! {
            <svg
                class="qr"
                viewBox=format!("0 0 {size} {size}")
                role="img"
                aria-label="QR code"
                shape-rendering="crispEdges"
            >
                <rect width="100%" height="100%" fill="#fff" />
                <path d=path fill="#000" />
            </svg>
        }
        .into_any(),
        None => view! { <p class="why">"The code cannot be drawn."</p> }.into_any(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_has_its_border_and_its_corner_marks() {
        let (path, size) = path("https://example.com?t=0123456789abcdef").expect("a code");
        assert_eq!((size - 2 * BORDER - 17) % 4, 0);
        assert!(path.starts_with("M4,4h1v1h-1z"), "the first corner mark");
        assert!(super::path(&"x".repeat(5000)).is_none());
    }
}
