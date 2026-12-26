//! Messages from vendors' clouds, for the extensions that take them (`docs/specs/protocols.md`
//! §5.8).
//!
//! The one kind of address under `/api/` that changes something and asks nobody to sign in: a
//! vendor's cloud can't. The secret in the address stands in for that, and the extension that
//! made it checks it. So whoever sends one learns nothing: a wrong secret, an extension that
//! isn't there and one that takes no webhooks are all the same 404, and the address is never
//! logged, since it holds the secret.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use irori_types::ExtensionId;

use super::AppState;

/// The largest message taken. A vendor's event is a few hundred bytes.
pub(super) const MOST_BODY: usize = 64 * 1024;

/// How many are passed on at once, over all extensions. The rest are told to come back.
pub(super) const AT_ONCE: usize = 8;

/// A secret short enough to guess is no secret, so nothing shorter reaches an extension.
const SECRET: std::ops::RangeInclusive<usize> = 32..=128;

pub(super) async fn receive(
    State(state): State<AppState>,
    Path((id, token)): Path<(String, String)>,
    body: String,
) -> StatusCode {
    let Ok(id) = ExtensionId::try_from(id) else {
        return StatusCode::NOT_FOUND;
    };
    let well_formed = SECRET.contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !well_formed {
        return StatusCode::NOT_FOUND;
    }
    let Ok(_place) = state.0.webhooks.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    if state.0.core.webhook(&id, token, body).await {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}
