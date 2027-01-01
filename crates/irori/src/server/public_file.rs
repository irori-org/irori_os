//! The one small file an extension may publish, for a vendor that reads it from the home's own
//! domain (`docs/specs/protocols.md` §5.9): a public key, say.
//!
//! Open to anyone who can reach Irori. The address holds only a name some manifest declares, and
//! the answer only what that extension put there to be read. It is always plain text: a page
//! here would run with Irori's own origin.

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::AppState;

pub(super) async fn read(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(text) = state.0.core.public_file(&name) else {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    };
    let headers = [
        (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // The vendor compares it right after it changes, so no copy on the way may be older.
        (header::CACHE_CONTROL, "no-store"),
    ];
    (headers, text).into_response()
}
