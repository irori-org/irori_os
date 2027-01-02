//! Connecting the Android app by a QR code (`docs/specs/config.md` §3.10).
//!
//! The page draws a code that holds where this home is reached, the fingerprint of its
//! certificate, and a sign-in code made for the person who is signed in. The app trades the
//! sign-in code for a session of its own.
//!
//! A sign-in code is as good as a password while it lasts, so it lasts five minutes, works once,
//! and is only good while the sign-in it was made from is. Only its SHA-256 is kept, in memory.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use irori_types::{SensorValue, UserId};
use serde::{Deserialize, Serialize};

use super::auth::{self, Actor};
use super::client::Client;
use super::trail::Trail;
use super::{AppState, refused};

/// How long a sign-in code is good for.
const CODE_LIFE: Duration = Duration::from_secs(5 * 60);

/// How this process is reached, known once it listens.
#[derive(Debug, Clone)]
pub struct Serving {
    pub address: SocketAddr,
    /// The certificate's SHA-256 fingerprint, when Irori serves https itself.
    pub fingerprint: Option<String>,
}

#[derive(Debug)]
struct Made {
    user: UserId,
    /// The sign-in it was made from, as `Auth::live_session` names it.
    session: String,
    at: Instant,
}

/// Sign-in codes that are still good, by their SHA-256.
#[derive(Debug, Default)]
pub(super) struct Codes(Mutex<HashMap<String, Made>>);

impl Codes {
    /// A new code, in place of the last one `user` made, on whichever screen. `None` when the machine gives no
    /// random bytes.
    fn make(&self, user: UserId, session: String) -> Option<String> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).ok()?;
        let code = auth::hex(&bytes);
        let mut codes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        codes.retain(|_, made| made.at.elapsed() < CODE_LIFE && made.user != user);
        codes.insert(
            auth::fingerprint(&code),
            Made {
                user,
                session,
                at: Instant::now(),
            },
        );
        Some(code)
    }

    /// Whose code it is, and the sign-in it was made from. It is used up either way.
    fn take(&self, code: &str) -> Option<(UserId, String)> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&auth::fingerprint(code))
            .filter(|made| made.at.elapsed() < CODE_LIFE)
            .map(|made| (made.user, made.session))
    }

    /// Ends the code of `user`: they put it away, or their password changed. The sign-in a password
    /// is changed from stays, and would keep its code good.
    pub(super) fn forget(&self, user: &UserId) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, made| &made.user != user);
    }

    #[cfg(test)]
    fn age(&self, by: Duration) {
        let mut codes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        for made in codes.values_mut() {
            made.at = made
                .at
                .checked_sub(by)
                .expect("the clock goes back far enough");
        }
    }
}

/// Where a phone can reach this home, as far as Irori knows. These are suggestions: the person can
/// change them, because Irori can't know every way it is reached.
#[derive(Debug, Serialize)]
struct Addresses {
    /// Whether Irori serves https itself. The app connects over nothing else at home.
    https: bool,
    fingerprint: Option<String>,
    home: Option<String>,
    outside: Option<String>,
    /// An extension opens Irori to the internet, but at which address isn't known here.
    outside_unknown: bool,
}

impl Addresses {
    fn find(state: &AppState, from: &Client, headers: &HeaderMap) -> Self {
        let serving = state.0.serving.get();
        let fingerprint = serving.and_then(|serving| serving.fingerprint.clone());
        let host = headers
            .get(header::HOST)
            .and_then(|host| host.to_str().ok());
        let outside = host
            .filter(|_| from.outside)
            .map(str::to_owned)
            .or_else(|| public_address(&state.0.core));
        Self {
            https: fingerprint.is_some(),
            home: serving
                .filter(|serving| serving.fingerprint.is_some())
                .and_then(|serving| home_address(host.filter(|_| !from.outside), serving.address)),
            outside_unknown: outside.is_none() && state.0.core.exposed(),
            outside,
            fingerprint,
        }
    }
}

/// What the page needs to draw the code.
#[derive(Debug, Serialize)]
struct Connect {
    code: String,
    /// How many seconds the code lasts.
    seconds: u64,
    #[serde(flatten)]
    addresses: Addresses,
}

/// `GET /api/phones/addresses`: what the page fills in before it asks for a code. A code lasts
/// minutes, so none is made until there is an address to put beside it.
pub async fn addresses(
    State(state): State<AppState>,
    Extension(from): Extension<Client>,
    Extension(who): Extension<Actor>,
    headers: HeaderMap,
) -> Response {
    let (Some(_), None) = (who.user.as_ref(), who.token.as_ref()) else {
        return refused(StatusCode::FORBIDDEN, CONNECT_SIGNED_IN.to_owned());
    };
    Json(Addresses::find(&state, &from, &headers)).into_response()
}

const CONNECT_SIGNED_IN: &str = "Sign in with a password to connect a phone.";

/// `POST /api/phones/code`: a sign-in code for the person asking, for their own phone.
pub async fn make(
    State(state): State<AppState>,
    Extension(from): Extension<Client>,
    Extension(who): Extension<Actor>,
    headers: HeaderMap,
) -> Response {
    let (Some(user), None) = (who.user.as_ref(), who.token.as_ref()) else {
        return refused(StatusCode::FORBIDDEN, CONNECT_SIGNED_IN.to_owned());
    };
    let Some(session) = state.0.auth.live_session(&headers) else {
        return refused(StatusCode::UNAUTHORIZED, "Sign in again.".to_owned());
    };
    let Some(code) = state.0.phone_codes.make(user.id.clone(), session) else {
        return refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The machine gave no random bytes. Try again.".to_owned(),
        );
    };
    Json(Connect {
        code,
        seconds: CODE_LIFE.as_secs(),
        addresses: Addresses::find(&state, &from, &headers),
    })
    .into_response()
}

/// `DELETE /api/phones/code`: ends the code of the person asking, before a phone used it.
pub async fn cancel(State(state): State<AppState>, Extension(who): Extension<Actor>) -> Response {
    let (Some(user), None) = (who.user.as_ref(), who.token.as_ref()) else {
        return refused(StatusCode::FORBIDDEN, "Sign in with a password.".to_owned());
    };
    state.0.phone_codes.forget(&user.id);
    StatusCode::NO_CONTENT.into_response()
}

/// Where a phone on the home's network finds Irori: the address this browser uses, unless that
/// only works on this machine; else this machine's own. In a container only the first is right.
fn home_address(host: Option<&str>, serving: SocketAddr) -> Option<String> {
    if let Some(host) = host.filter(|host| !this_machine(host)) {
        return Some(host.to_owned());
    }
    let ip = match serving.ip() {
        ip if ip.is_unspecified() => own_address()?,
        // It answers nobody else.
        ip if ip.is_loopback() => return None,
        ip => ip,
    };
    Some(SocketAddr::new(ip, serving.port()).to_string())
}

/// Whether `host`, with or without a port, means the machine that asks.
fn this_machine(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        // The last colon of `[::1]` is not before a port.
        Some((name, port)) if !port.ends_with(']') => name,
        _ => host,
    };
    let name = name.trim_start_matches('[').trim_end_matches(']');
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// The address this machine has on the network its traffic leaves by. Connecting a UDP socket
/// chooses the way and sends nothing; the address is one kept for documentation (RFC 5737).
fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// The public address an extension that opens Irori to the internet says it has: the first
/// `https://` address in a text sensor of its. Known once its device is added.
fn public_address(core: &irori_core::Core) -> Option<String> {
    let opens: Vec<_> = core
        .extensions()
        .into_iter()
        .filter(|(_, overview)| overview.info.as_ref().is_some_and(|info| info.exposes))
        .map(|(id, _)| id)
        .collect();
    // whole-home: where Irori itself is reached, which everybody who signs in outside knows.
    core.entities()
        .into_iter()
        .filter(|entity| {
            opens
                .iter()
                .any(|id| id.as_str() == entity.protocol.as_str())
        })
        .filter_map(|entity| core.state(&entity.id)?.state)
        .find_map(|state| match state {
            irori_types::State::Sensor(sensor) => match sensor.value {
                SensorValue::Text(text) => first_https(&text),
                _ => None,
            },
            _ => None,
        })
}

fn first_https(text: &str) -> Option<String> {
    text.split([',', ' '])
        .find_map(|part| part.strip_prefix("https://"))
        .map(|host| host.trim_end_matches('/').to_owned())
        .filter(|host| !host.is_empty())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Given {
    code: String,
}

/// Never the code.
impl std::fmt::Debug for Given {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Given").finish_non_exhaustive()
    }
}

/// `POST /api/session/code`: a sign-in code, for a session. Open to anyone who can reach Irori,
/// like signing in with a password. Tries aren't counted: nobody guesses 256 bits.
pub async fn sign_in(
    State(state): State<AppState>,
    Extension(from): Extension<Client>,
    Extension(trail): Extension<Trail>,
    Json(given): Json<Given>,
) -> Response {
    let people = state.0.config.people().await;
    let user = state
        .0
        .phone_codes
        .take(&given.code)
        // Signed out since, or their password was taken away: the code went with it. One that
        // was changed ends the codes itself.
        .filter(|(user, session)| state.0.auth.still_in(session, user))
        .filter(|(user, _)| people.hashes.contains_key(user))
        .and_then(|(user, _)| people.user(&user).cloned());
    let Some(user) = user else {
        return refused(
            StatusCode::UNAUTHORIZED,
            "This code has expired or was already used. Create a new one in Settings.".to_owned(),
        );
    };
    auth::signed_in(&state, user, from, &trail, None).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn nico() -> UserId {
        UserId::try_from("nico").unwrap()
    }

    #[test]
    fn a_code_works_once_and_not_for_long() {
        let codes = Codes::default();
        let code = codes.make(nico(), "browser".into()).unwrap();
        assert_eq!(codes.take("another"), None);
        assert_eq!(codes.take(&code), Some((nico(), "browser".into())));
        assert_eq!(codes.take(&code), None);

        let late = codes.make(nico(), "browser".into()).unwrap();
        codes.age(CODE_LIFE);
        assert_eq!(codes.take(&late), None);
    }

    #[test]
    fn a_new_code_replaces_the_last_one_of_the_same_person() {
        let codes = Codes::default();
        let first = codes.make(nico(), "browser".into()).unwrap();
        let leo = UserId::try_from("leo").unwrap();
        let theirs = codes.make(leo, "tablet".into()).unwrap();
        let second = codes.make(nico(), "laptop".into()).unwrap();
        assert_eq!(codes.take(&first), None);
        assert!(codes.take(&second).is_some() && codes.take(&theirs).is_some());
    }

    #[test]
    fn the_home_address_is_one_another_machine_can_use() {
        let all: SocketAddr = "0.0.0.0:8480".parse().unwrap();
        let home = |host, serving| home_address(host, serving);
        assert_eq!(
            home(Some("hearth.local:8480"), all).as_deref(),
            Some("hearth.local:8480")
        );
        let one: SocketAddr = "192.168.1.20:8480".parse().unwrap();
        for here in [
            "localhost:8480",
            "127.0.0.1:8480",
            "[::1]:8480",
            "LOCALHOST",
        ] {
            assert_eq!(
                home(Some(here), one).as_deref(),
                Some("192.168.1.20:8480"),
                "{here}"
            );
            assert_eq!(home(Some(here), "127.0.0.1:8480".parse().unwrap()), None);
        }
        assert!(!this_machine("[fd00::1]:8480") && !this_machine("192.168.1.20"));
        // Whatever this machine has, it is never one that means "this machine".
        if let Some(found) = home(None, all) {
            assert!(!this_machine(&found), "{found}");
        }
    }

    #[test]
    fn the_public_address_is_the_first_one_said() {
        assert_eq!(
            first_https("https://a.example.com, https://b.example.com").as_deref(),
            Some("a.example.com")
        );
        for none in ["", "http://a.example.com", "connected", "https://"] {
            assert_eq!(first_https(none), None, "{none}");
        }
    }
}
