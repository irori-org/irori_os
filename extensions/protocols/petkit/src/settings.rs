//! What the PetKit extension can be told: the account it signs in with, where that account lives,
//! the home's time zone, and how many calls a day it may make.
//!
//! The password is a secret (`writeOnly`): kept in `secrets.toml`, never sent back to a page,
//! never printed. Nothing is required, so the extension starts before it's set up; the account's
//! four fields go together, and a half-filled account is refused.

use irori_cloud::Secret;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};

/// The fewest and most calls a day a person can allow. PetKit publishes no limit; the most is
/// about what Home Assistant's PetKit integration makes polling four devices every minute.
pub const FEWEST_DAILY_CALLS: u32 = 200;
pub const MOST_DAILY_CALLS: u32 = 20_000;

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
pub struct Settings {
    /// Email address of the PetKit account. Signing in can end the session of another client
    /// that uses the same account, such as Home Assistant. To avoid this, use a second PetKit
    /// account with the devices shared to it.
    #[schemars(title = "Email", with = "String", default = "blank")]
    pub email: Option<String>,
    /// Password of the PetKit account.
    #[schemars(title = "Password")]
    pub password: Option<Secret>,
    /// Country or region where the account was registered, as listed in the PetKit app, for
    /// example `JP`, `US` or `DE`. Determines which PetKit server holds the account.
    #[schemars(title = "Country or region", with = "String", default = "blank")]
    pub region: Option<String>,
    /// Time zone of the home, for example `Asia/Tokyo`. PetKit counts daily feed totals in this
    /// time zone.
    #[schemars(title = "Time zone", with = "String", default = "blank")]
    pub time_zone: Option<String>,
    /// Maximum PetKit API calls per day. PetKit publishes no limit. Other clients on the same
    /// account, such as Home Assistant, make their own calls. Each device reading uses one call.
    #[schemars(
        title = "Calls a day",
        default = "default_daily_calls",
        range(min = 200, max = 20_000)
    )]
    pub daily_calls: u32,
}

/// The four together: there is no signing in with fewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub email: String,
    pub password: Secret,
    /// Upper case.
    pub region: String,
    pub time_zone: jiff::tz::TimeZone,
    /// The time zone's IANA name, as given.
    pub time_zone_name: String,
}

impl Settings {
    pub fn account(&self) -> Option<Account> {
        let time_zone_name = self.time_zone.clone()?;
        Some(Account {
            email: self.email.clone()?,
            password: self.password.clone()?,
            region: self.region.clone()?,
            time_zone: jiff::tz::db().get(&time_zone_name).ok()?,
            time_zone_name,
        })
    }
}

/// Blank: what the form starts the account's fields at. They're in its body, not folded away
/// under "Advanced" as a field that may be left unset would be: there's no use without them.
fn blank() -> String {
    String::new()
}

fn default_daily_calls() -> u32 {
    3_000
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    password: Option<Secret>,
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    time_zone: Option<String>,
    #[serde(default = "default_daily_calls")]
    daily_calls: u32,
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Raw::deserialize(deserializer)?;
        let text = |value: Option<String>| {
            value
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let email = text(raw.email);
        let password = raw.password.filter(|secret| !secret.expose().is_empty());
        let region = text(raw.region).map(|region| region.to_ascii_uppercase());
        let time_zone = text(raw.time_zone);
        let given = [
            email.is_some(),
            password.is_some(),
            region.is_some(),
            time_zone.is_some(),
        ];
        if given.iter().any(|given| *given) && !given.iter().all(|given| *given) {
            return Err(serde::de::Error::custom(
                "enter the email address, password, country or region, and time zone together, or leave all of them empty",
            ));
        }
        if let Some(zone) = &time_zone
            && jiff::tz::db().get(zone).is_err()
        {
            return Err(serde::de::Error::custom(format!(
                "{zone:?} is not a known time zone. Use an IANA name such as Asia/Tokyo"
            )));
        }
        if !(FEWEST_DAILY_CALLS..=MOST_DAILY_CALLS).contains(&raw.daily_calls) {
            return Err(serde::de::Error::custom(format!(
                "calls a day must be between {FEWEST_DAILY_CALLS} and {MOST_DAILY_CALLS}"
            )));
        }
        Ok(Settings {
            email,
            password,
            region,
            time_zone,
            daily_calls: raw.daily_calls,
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

    fn whole() -> serde_json::Value {
        json!({
            "email": " cat@example.com ",
            "password": "hunter2\n",
            "region": "jp",
            "time_zone": "Asia/Tokyo",
        })
    }

    #[test]
    fn nothing_is_required_so_the_extension_starts_without_setup() {
        let schema = serde_json::to_value(schemars::schema_for!(Settings)).expect("a schema");
        assert_eq!(schema.get("required"), None, "{schema:#}");
        // Not nullable, so the settings form shows them rather than folding them away.
        for field in ["email", "region", "time_zone"] {
            assert_eq!(
                schema["properties"][field]["type"],
                json!("string"),
                "{field}"
            );
        }
        let settings = load(json!({})).expect("valid");
        assert_eq!(settings.account(), None);
        assert_eq!(settings.daily_calls, 3_000);
    }

    #[test]
    fn the_account_comes_whole_and_its_password_never_shows() {
        let account = load(whole()).expect("valid").account().expect("an account");
        assert_eq!(account.email, "cat@example.com");
        assert_eq!(account.region, "JP");
        assert_eq!(account.password.expose(), "hunter2");
        assert!(!format!("{account:?}").contains("hunter2"));

        let mut half = whole();
        half["password"] = json!("");
        let error = load(half).expect_err("no password");
        assert!(error.contains("together"), "{error}");
        assert!(!error.contains("example.com"), "{error}");
    }

    #[test]
    fn an_unknown_time_zone_is_refused() {
        let mut settings = whole();
        settings["time_zone"] = json!("Mars/Olympus");
        assert!(load(settings).expect_err("unknown").contains("time zone"));
    }

    #[test]
    fn calls_a_day_stay_in_range() {
        assert!(load(json!({ "daily_calls": 50 })).is_err());
        assert!(load(json!({ "daily_calls": 50_000 })).is_err());
        assert_eq!(
            load(json!({ "daily_calls": 500 }))
                .expect("valid")
                .daily_calls,
            500
        );
    }
}
