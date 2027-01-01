//! What the Eufy extension can be told: the account it signs in with, and how long live video may
//! run.
//!
//! The password is a secret (`writeOnly`): kept in `secrets.toml`, never sent back to a page,
//! never printed. Nothing is required, so the extension starts before it's set up; the account's
//! three fields go together, and a half-filled account is refused.

use std::time::Duration;

use irori_cloud::Secret;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};

pub const SHORTEST_LIVE_MINUTES: u32 = 1;
pub const LONGEST_LIVE_MINUTES: u32 = 10;

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
pub struct Settings {
    /// Email address of the Eufy account. Signing in may sign out the Eufy app or Home Assistant
    /// if they use the same account. To avoid this, use a second Eufy account that the cameras
    /// are shared with. To change the guard mode, that account must be an administrator of the
    /// home in the Eufy app.
    #[schemars(title = "Email", with = "String", default = "blank")]
    pub email: Option<String>,
    /// Password of the Eufy account.
    #[schemars(title = "Password")]
    pub password: Option<Secret>,
    /// Two-letter code of the country selected when the account was created, for example `JP`,
    /// `US` or `DE`. It selects the Eufy server. With the wrong country, no cameras are found.
    #[schemars(title = "Country", with = "String", default = "blank")]
    pub country: Option<String>,
    /// Live video stops after this many minutes, to save the camera's battery. Open the video
    /// again to continue.
    #[schemars(
        title = "Live video limit (minutes)",
        default = "default_live_minutes",
        range(min = 1, max = 10)
    )]
    pub live_minutes: u32,
}

/// The three together: there is no signing in with fewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub email: String,
    pub password: Secret,
    /// Upper case.
    pub country: String,
}

impl Settings {
    pub fn account(&self) -> Option<Account> {
        Some(Account {
            email: self.email.clone()?,
            password: self.password.clone()?,
            country: self.country.clone()?,
        })
    }

    pub fn live_limit(&self) -> Duration {
        Duration::from_secs(u64::from(self.live_minutes) * 60)
    }
}

/// Blank: what the form starts the account's fields at, so it shows them rather than folding them
/// away under "Advanced".
fn blank() -> String {
    String::new()
}

fn default_live_minutes() -> u32 {
    2
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    password: Option<Secret>,
    #[serde(default)]
    country: Option<String>,
    #[serde(default = "default_live_minutes")]
    live_minutes: u32,
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let raw = Raw::deserialize(deserializer)?;
        let text = |value: Option<String>| {
            value
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let email = text(raw.email);
        let password = raw.password.filter(|secret| !secret.expose().is_empty());
        let country = text(raw.country).map(|country| country.to_ascii_uppercase());
        let given = [email.is_some(), password.is_some(), country.is_some()];
        if given.contains(&true) && given.contains(&false) {
            return Err(Error::custom(
                "enter the email address, password and country together, or leave all of them empty",
            ));
        }
        if let Some(country) = &country
            && !(country.len() == 2 && country.bytes().all(|b| b.is_ascii_uppercase()))
        {
            return Err(Error::custom(format!(
                "{country:?} is not a two-letter country code such as JP or US"
            )));
        }
        if !(SHORTEST_LIVE_MINUTES..=LONGEST_LIVE_MINUTES).contains(&raw.live_minutes) {
            return Err(Error::custom(format!(
                "the live video limit must be between {SHORTEST_LIVE_MINUTES} and \
                 {LONGEST_LIVE_MINUTES} minutes"
            )));
        }
        Ok(Settings {
            email,
            password,
            country,
            live_minutes: raw.live_minutes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn load(value: serde_json::Value) -> Result<Settings, String> {
        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    #[test]
    fn nothing_is_required_so_the_extension_starts_without_setup() {
        let schema = serde_json::to_value(schemars::schema_for!(Settings)).expect("a schema");
        assert_eq!(schema.get("required"), None, "{schema:#}");
        let settings = load(json!({})).expect("valid");
        assert_eq!(settings.account(), None);
        assert_eq!(settings.live_limit(), Duration::from_secs(120));
    }

    #[test]
    fn the_account_comes_whole_and_its_password_never_shows() {
        let account = load(json!({
            "email": " cam@example.com ", "password": "hunter2", "country": "jp"
        }))
        .expect("valid")
        .account()
        .expect("an account");
        assert_eq!(account.email, "cam@example.com");
        assert_eq!(account.country, "JP");
        assert!(!format!("{account:?}").contains("hunter2"));
        let error = load(json!({ "email": "cam@example.com" })).expect_err("half");
        assert!(error.contains("together"), "{error}");
    }

    #[test]
    fn the_country_and_the_limit_are_checked() {
        let whole = |country: &str, minutes: u32| {
            load(json!({
                "email": "a@example.com", "password": "x", "country": country,
                "live_minutes": minutes
            }))
        };
        assert!(whole("Japan", 2).is_err());
        assert!(whole("JP", 0).is_err());
        assert!(whole("JP", 11).is_err());
        assert!(whole("JP", 10).is_ok());
    }
}
