//! The setup code: what a home with no owner asks for before it answers (`docs/specs/api.md`
//! §1.1).
//!
//! Until an owner has a password, Irori trusts whoever reaches it to look after the home. That
//! is meant for the person installing it, but a web page open in that person's browser can reach
//! it too (by DNS rebinding, a page can make the browser treat this server as the page's own
//! site). So an unowned home makes a random code, shows it only where Irori was started (its
//! output, its log, and `<data>/setup.code`, readable by Irori's own user), and answers nothing
//! under `/api/` but its health, the session and the code's own address without it. The page
//! asks for the code once and gets a cookie; the CLI on this machine reads the file; a script
//! elsewhere sends `x-irori-setup-code`. Once the owner is set up the code is gone, and taking
//! the owner's password out of the files makes a new one.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;

use super::auth::{Client, Trier};
use super::trail::Trail;
use super::{AppState, refused};
use crate::config::People;

/// The file next to `cli.url`, so the CLI finds it the same way.
pub const FILE: &str = "setup.code";
/// What a program sends it in.
pub const HEADER: &str = "x-irori-setup-code";
/// What the page carries it in, once typed.
pub const COOKIE: &str = "irori_setup";
/// Nobody guesses twelve of `ALPHABET` by asking, however fast.
const LENGTH: usize = 12;
/// No 0/O or 1/I/L, so it can be read off a screen and typed: 31 characters, so twelve of them
/// are 59 bits.
const ALPHABET: &[u8; 31] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
/// Long enough to finish setting up in; the code is gone after that anyway.
const COOKIE_LIFE: Duration = Duration::from_secs(24 * 60 * 60);

pub const NEEDED: &str = "this home has no owner yet: enter the setup code shown where Irori was \
                          started (its output or log, or the setup.code file in its data folder)";

#[derive(Debug)]
pub struct SetupCode {
    path: PathBuf,
    held: Mutex<Held>,
}

#[derive(Debug)]
enum Held {
    /// Not looked at yet this boot.
    Unknown,
    /// The home has an owner, and the file is gone.
    Owned,
    Code(String),
}

impl SetupCode {
    pub fn new(data: &Path) -> Self {
        Self {
            path: data.join(FILE),
            held: Mutex::new(Held::Unknown),
        }
    }

    /// The code this home asks for: kept while it has no owner (read from the file, or made
    /// and written), and forgotten, file and all, once it has one. Touches the disk only when
    /// that changes.
    pub fn wanted(&self, owned: bool) -> Option<String> {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match (&*held, owned) {
            (Held::Owned, true) => return None,
            (Held::Code(code), false) => return Some(code.clone()),
            (_, true) => {
                match fs::remove_file(&self.path) {
                    Ok(()) => tracing::info!("the home has its owner: the setup code is gone"),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => tracing::error!(%err, "could not remove the setup code"),
                }
                *held = Held::Owned;
                return None;
            }
            (_, false) => {}
        }
        let code = match fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| well_formed(&text))
        {
            Some(code) => code,
            None => {
                let code = make();
                if let Err(err) = write_private(&self.path, &code) {
                    tracing::error!(%err, path = %self.path.display(), "could not write the setup code");
                }
                code
            }
        };
        announce(&code, &self.path);
        *held = Held::Code(code.clone());
        Some(code)
    }

    /// As Irori starts: a code it finds but can't have made for this home is thrown away, so a
    /// new one is made. That is one in a data folder that had no database yet (a folder that
    /// came from somewhere, unpacked here), or one others could read.
    pub fn at_start(&self, new_home: bool) {
        let Ok(found) = fs::symlink_metadata(&self.path) else {
            return;
        };
        if !new_home && private(&found) {
            return;
        }
        match fs::remove_file(&self.path) {
            Ok(()) => tracing::warn!(
                path = %self.path.display(),
                "found a setup code this home did not make: making a new one"
            ),
            Err(err) => tracing::error!(%err, "could not remove a setup code found at start"),
        }
    }

    /// Whether this home was last seen with an owner.
    fn thinks_owned(&self) -> bool {
        matches!(
            *self
                .held
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            Held::Owned
        )
    }

    /// Whether `presented` is the code. Always false once there is an owner.
    pub fn accepts(&self, owned: bool, presented: Option<&str>) -> bool {
        match (self.wanted(owned), presented.map(normalize)) {
            (Some(code), Some(given)) => same(code.as_bytes(), given.as_bytes()),
            _ => false,
        }
    }
}

/// Said where the person who started Irori will see it: on the terminal even when the log is
/// filtered, and in the log for systemd's journal and a container's log.
fn announce(code: &str, path: &Path) {
    eprintln!(
        "\n  This home has no owner yet. To set it up, open the page and enter this code:\n\n      \
         {}\n\n  Type it only into IroriOS's own page, at the address you opened. \
         (It is also in {}.)\n",
        shown(code),
        path.display()
    );
    tracing::warn!(
        code = %shown(code),
        "this home has no owner yet: the setup code is needed to set it up"
    );
}

/// Who is in the home, as it is now. A request reads the people as it arrives, and one that
/// arrived just before the owner was set up still says there is none: asked again, it would
/// make a new code after setup and announce it. The owner is only ever seen after being
/// written, so an earlier "no owner" is read again; a later one is the owner's password
/// really taken out of the files.
pub async fn fresh(state: &AppState, people: People) -> People {
    if !people.owned() && state.0.setup_code.thinks_owned() {
        state.0.config.people().await
    } else {
        people
    }
}

/// `ABCDEFGHJKMN` as `ABCD-EFGH-JKMN`.
pub fn shown(code: &str) -> String {
    code.as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

/// What was typed, the way it is compared: capitals, dashes and spaces left out.
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// The file's code, if the file holds one.
fn well_formed(text: &str) -> Option<String> {
    let code = normalize(text);
    (code.len() == LENGTH && code.bytes().all(|b| ALPHABET.contains(&b))).then_some(code)
}

fn make() -> String {
    let mut bytes = [0u8; LENGTH];
    getrandom::fill(&mut bytes).expect("the OS must be able to hand over random bytes");
    // 31 letters and digits; a byte modulo 31 is near enough even for a code this long, and
    // rejection keeps it exactly even.
    let mut code = String::with_capacity(LENGTH);
    let mut at = 0;
    while code.len() < LENGTH {
        if at == bytes.len() {
            getrandom::fill(&mut bytes).expect("the OS must be able to hand over random bytes");
            at = 0;
        }
        let byte = bytes[at];
        at += 1;
        if byte < 248 {
            code.push(ALPHABET[usize::from(byte % 31)] as char);
        }
    }
    code
}

/// Compared without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A file of its own that only Irori's user can read: what `write_private` makes.
fn private(found: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        found.is_file() && found.permissions().mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        found.is_file()
    }
}

fn write_private(path: &Path, code: &str) -> std::io::Result<()> {
    let _ = fs::remove_file(path);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    writeln!(file, "{}", shown(code))
}

/// The code a request carries: the header a program sends, else the page's cookie.
pub fn presented(headers: &HeaderMap) -> Option<&str> {
    if let Some(value) = headers.get(HEADER).and_then(|value| value.to_str().ok()) {
        return Some(value);
    }
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, code)| code)
}

/// Whether the code a request carries is the page's cookie, not a program's header: where
/// `presented` takes it from, so the two can't disagree (a header that isn't text is no header).
pub fn by_cookie(headers: &HeaderMap) -> bool {
    !headers
        .get(HEADER)
        .is_some_and(|value| value.to_str().is_ok())
}

/// Whether `path` is one an unowned home answers without the code.
pub fn open_without(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    if !path.starts_with("/api/") && path != "/api" {
        // The page and its files, and extensions' static pages.
        return true;
    }
    matches!(
        (method, path),
        (&Method::GET | &Method::HEAD, "/api/health" | "/api/session")
            | (&Method::POST, "/api/setup/code")
    )
}

/// The setup addresses: asked for the code whenever there is no owner, even when somebody else
/// already has a password.
pub fn setting_up(path: &str) -> bool {
    path == "/api/setup" || path.starts_with("/api/setup/backup/")
}

#[derive(Debug, Deserialize)]
pub struct Typed {
    code: String,
}

/// `POST /api/setup/code`: the page's way in. The right code gets a cookie that carries it.
/// Wrong ones are counted per machine like wrong passwords, so nobody fills the activity log
/// with guesses.
pub async fn enter(
    State(state): State<AppState>,
    Extension(Client(from)): Extension<Client>,
    Extension(trail): Extension<Trail>,
    Json(typed): Json<Typed>,
) -> Response {
    let owned = fresh(&state, state.0.config.people().await).await.owned();
    if owned {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "this home already has an owner; sign in instead".to_owned(),
        );
    }
    let trier: Trier = (None, from);
    if let Err(wait) = state.0.auth.try_now(&trier) {
        // Not written down: a row per try while waiting is the flood the wait is for.
        return refused(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "too many wrong codes; try again in {} seconds",
                wait.as_secs().max(1)
            ),
        );
    }
    if !state.0.setup_code.accepts(owned, Some(&typed.code)) {
        trail.detail("wrong setup code");
        return refused(
            StatusCode::FORBIDDEN,
            "incorrect setup code: check the output where Irori was started".to_owned(),
        );
    }
    state.0.auth.got_in(&trier);
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, cookie(&normalize(&typed.code)));
    response
}

fn cookie(code: &str) -> HeaderValue {
    let secure = if super::auth::cookies_over_tls() {
        "; Secure"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "{COOKIE}={code}; Path=/; Max-Age={}; HttpOnly; SameSite=Strict{secure}",
        COOKIE_LIFE.as_secs()
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_made_code_is_twelve_readable_characters() {
        for _ in 0..200 {
            let code = make();
            assert_eq!(code.len(), LENGTH);
            assert!(well_formed(&code).is_some(), "{code}");
            assert!(!code.contains(['0', 'O', '1', 'I', 'L']), "{code}");
        }
        assert_ne!(make(), make());
    }

    #[test]
    fn typed_codes_are_forgiving_about_case_and_dashes() {
        assert_eq!(normalize(" abcd-efgh-jkmn \n"), "ABCDEFGHJKMN");
        assert_eq!(shown("ABCDEFGHJKMN"), "ABCD-EFGH-JKMN");
        assert!(well_formed("ABCD-EFGH-JKM").is_none());
        assert!(well_formed("ABCD-EFGH-JKM0").is_none());
    }

    #[test]
    fn the_code_lives_while_there_is_no_owner() {
        let dir = tempfile::tempdir().unwrap();
        let codes = SetupCode::new(dir.path());
        let code = codes.wanted(false).unwrap();
        let file = dir.path().join(FILE);
        assert_eq!(
            well_formed(&fs::read_to_string(&file).unwrap()),
            Some(code.clone())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        }
        // The same code after a restart: a browser that typed it keeps working.
        assert_eq!(SetupCode::new(dir.path()).wanted(false), Some(code.clone()));
        assert!(codes.accepts(false, Some(&shown(&code).to_lowercase())));
        assert!(!codes.accepts(false, Some("ABCD-EFGH-JKMN")));
        assert!(!codes.accepts(false, None));

        // An owner: gone, and no code is accepted.
        assert!(codes.wanted(true).is_none());
        assert!(!file.exists());
        assert!(!codes.accepts(true, Some(&code)));

        // A code found that this home didn't make is replaced as Irori starts.
        drop(codes);
        let shared = dir.path().join("shared");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join(FILE), "ABCD-EFGH-JKMN\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(shared.join(FILE), fs::Permissions::from_mode(0o644)).unwrap();
            let codes = SetupCode::new(&shared);
            codes.at_start(false);
            assert_ne!(codes.wanted(false).as_deref(), Some("ABCDEFGHJKMN"));
        }
        let unpacked = dir.path().join("unpacked");
        fs::create_dir_all(&unpacked).unwrap();
        write_private(&unpacked.join(FILE), "ABCDEFGHJKMN").unwrap();
        let codes = SetupCode::new(&unpacked);
        codes.at_start(true);
        assert_ne!(codes.wanted(false).as_deref(), Some("ABCDEFGHJKMN"));
        // One it made itself is kept across a restart.
        let kept = codes.wanted(false);
        let again = SetupCode::new(&unpacked);
        again.at_start(false);
        assert_eq!(again.wanted(false), kept);
    }

    #[test]
    fn a_removed_owner_gets_a_new_code() {
        let dir = tempfile::tempdir().unwrap();
        let codes = SetupCode::new(dir.path());
        let code = codes.wanted(false).unwrap();
        assert!(codes.wanted(true).is_none());
        let file = dir.path().join(FILE);
        // The owner's password taken out of the files: a new code, not the old one.
        let again = codes.wanted(false).unwrap();
        assert_ne!(again, code);
        assert!(file.exists());
    }
}
